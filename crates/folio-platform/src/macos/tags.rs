//! Finder tags and their colors.
//!
//! Finder stores an item's tags in the `com.apple.metadata:_kMDItemUserTags`
//! attribute, one string per tag in the form `Name` or `Name\nColorNumber`.
//! Spotlight indexes that attribute, so `NativeQuery::tag` finds what is set
//! here. Reading and writing go to the attribute directly because the
//! `NSURLTagNamesKey` resource value carries names only and would lose colors.
//!
//! Limits of this approach:
//! - Finder keeps a registry of tag names and colors in its own preferences.
//!   That registry has no public API, so a tag that this module creates with a
//!   color is colored on the item, but does not appear in Finder's sidebar
//!   until Finder itself uses the tag.
//! - Finder also mirrors a single color into the legacy label bits of
//!   `com.apple.FinderInfo`. This module leaves those bits alone, so programs
//!   that read only the legacy label do not see tag changes.

use std::{ffi::CString, io, path::Path};

use objc2_app_kit::NSColor;

use super::{tag_plist, xattr};

const TAGS_ATTRIBUTE: &str = "com.apple.metadata:_kMDItemUserTags";
/// Finder's own limit for a tag name.
const MAX_NAME_CHARS: usize = 255;
const MAX_TAGS: usize = 64;

/// The color of a Finder tag. The numbers are what Finder stores.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TagColor {
    None,
    Gray,
    Green,
    Purple,
    Blue,
    Yellow,
    Red,
    Orange,
}

impl TagColor {
    /// The seven colors Finder offers, in the order of its Tags menu.
    pub const ALL: [TagColor; 7] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Blue,
        Self::Purple,
        Self::Gray,
    ];

    fn number(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Gray => 1,
            Self::Green => 2,
            Self::Purple => 3,
            Self::Blue => 4,
            Self::Yellow => 5,
            Self::Red => 6,
            Self::Orange => 7,
        }
    }

    fn from_number(number: u8) -> Self {
        match number {
            1 => Self::Gray,
            2 => Self::Green,
            3 => Self::Purple,
            4 => Self::Blue,
            5 => Self::Yellow,
            6 => Self::Red,
            7 => Self::Orange,
            _ => Self::None,
        }
    }

    /// The English name that Finder gives the standard tag of this color.
    /// Finder uses translated names on a Mac set to another language, and a
    /// user may rename them, so match tags by color, not by this name.
    pub fn standard_name(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Gray => "Gray",
            Self::Green => "Green",
            Self::Purple => "Purple",
            Self::Blue => "Blue",
            Self::Yellow => "Yellow",
            Self::Red => "Red",
            Self::Orange => "Orange",
        }
    }

    /// The color as the system draws it right now, as `0xRRGGBB`. Follows the
    /// user's appearance and accessibility settings, so ask again when the
    /// theme changes. `None` has no color.
    pub fn system_rgb(self) -> Option<u32> {
        let color = match self {
            Self::None => return None,
            Self::Gray => NSColor::systemGrayColor(),
            Self::Green => NSColor::systemGreenColor(),
            Self::Purple => NSColor::systemPurpleColor(),
            Self::Blue => NSColor::systemBlueColor(),
            Self::Yellow => NSColor::systemYellowColor(),
            Self::Red => NSColor::systemRedColor(),
            Self::Orange => NSColor::systemOrangeColor(),
        };
        let color = color.colorUsingColorSpace(&objc2_app_kit::NSColorSpace::sRGBColorSpace())?;
        let component = |value: f64| (value.clamp(0., 1.) * 255.).round() as u32;
        Some(
            component(color.redComponent()) << 16
                | component(color.greenComponent()) << 8
                | component(color.blueComponent()),
        )
    }
}

/// One tag on an item.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FinderTag {
    pub name: String,
    pub color: TagColor,
}

impl FinderTag {
    /// The tag Finder shows for `color`, such as `Red`.
    pub fn standard(color: TagColor) -> Self {
        Self {
            name: color.standard_name().to_owned(),
            color,
        }
    }

    fn encode(&self) -> String {
        match self.color {
            TagColor::None => self.name.clone(),
            color => format!("{}\n{}", self.name, color.number()),
        }
    }

    fn decode(stored: &str) -> Option<Self> {
        let (name, color) = match stored.split_once('\n') {
            Some((name, number)) => (
                name,
                number
                    .trim()
                    .parse()
                    .map_or(TagColor::None, TagColor::from_number),
            ),
            None => (stored, TagColor::None),
        };
        (!name.is_empty()).then(|| Self {
            name: name.to_owned(),
            color,
        })
    }
}

/// The Finder tags of `path`, in the order Finder shows them. Reads one
/// attribute and never opens the file, so it is safe for online-only items.
pub fn finder_tags(path: &Path) -> io::Result<Vec<FinderTag>> {
    let path = xattr::c_path(path)?;
    let name = CString::new(TAGS_ATTRIBUTE).expect("constant has no null character");
    let value = match xattr::read_value(&path, &name) {
        Ok(value) => value,
        Err(error) if xattr::is_missing(&error) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let stored = tag_plist::decode_string_array(&value).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "The Finder tags of this item are in a format Folio does not understand",
        )
    })?;
    // A partial decode would silently discard unknown tags on the next edit.
    stored
        .iter()
        .map(|value| {
            let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Unrecognized Finder tag");
            let tag = FinderTag::decode(value).ok_or_else(invalid)?;
            if tag.encode() != *value && *value != format!("{}\n0", tag.name) {
                return Err(invalid());
            }
            Ok(tag)
        })
        .collect()
}

/// Replace the Finder tags of `path` with `tags`. An empty list removes the
/// attribute, as Finder does. Repeated names (ignoring case) keep the first
/// entry.
///
/// Fails with `InvalidInput`, before touching the item, if a name is empty,
/// is longer than Finder allows or contains a control character.
pub fn set_finder_tags(path: &Path, tags: &[FinderTag]) -> io::Result<()> {
    let tags = validated_tags(tags)?;
    let path = xattr::c_path(path)?;
    let name = CString::new(TAGS_ATTRIBUTE).expect("constant has no null character");
    if tags.is_empty() {
        return xattr::remove(&path, &name);
    }
    let stored: Vec<String> = tags.iter().map(|tag| tag.encode()).collect();
    let encoded = tag_plist::encode_string_array(&stored);
    if encoded.len() > xattr::MAX_VALUE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Finder tags exceed the attribute size limit",
        ));
    }
    xattr::write_value(&path, &name, &encoded)
}

fn validated_tags(tags: &[FinderTag]) -> io::Result<Vec<&FinderTag>> {
    let mut accepted: Vec<&FinderTag> = Vec::new();
    for tag in tags {
        let invalid = |reason: &str| io::Error::new(io::ErrorKind::InvalidInput, reason.to_owned());
        if tag.name.trim().is_empty() {
            return Err(invalid("A tag needs a name"));
        }
        if tag.name.chars().count() > MAX_NAME_CHARS {
            return Err(invalid("A tag name can have at most 255 characters"));
        }
        if tag.name.chars().any(char::is_control) {
            return Err(invalid("A tag name cannot contain control characters"));
        }
        let duplicate = accepted
            .iter()
            .any(|kept| kept.name.to_lowercase() == tag.name.to_lowercase());
        if !duplicate {
            accepted.push(tag);
        }
    }
    if accepted.len() > MAX_TAGS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "An item can have at most 64 tags",
        ));
    }
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn tag(name: &str, color: TagColor) -> FinderTag {
        FinderTag {
            name: name.into(),
            color,
        }
    }

    #[test]
    fn tags_are_stored_the_way_finder_stores_them() {
        assert_eq!(FinderTag::standard(TagColor::Red).encode(), "Red\n6");
        assert_eq!(tag("Work", TagColor::None).encode(), "Work");
        assert_eq!(FinderTag::decode("Red\n6"), Some(tag("Red", TagColor::Red)));
        assert_eq!(FinderTag::decode("Work"), Some(tag("Work", TagColor::None)));
        assert_eq!(
            FinderTag::decode("Work\n0"),
            Some(tag("Work", TagColor::None))
        );
        assert_eq!(
            FinderTag::decode("Odd\n99"),
            Some(tag("Odd", TagColor::None))
        );
        assert_eq!(FinderTag::decode(""), None);
        for color in TagColor::ALL {
            assert_eq!(TagColor::from_number(color.number()), color);
        }
    }

    #[test]
    fn invalid_tags_are_refused_before_the_item_is_touched() {
        let missing = Path::new("/definitely/not/here");
        for bad in [
            tag("", TagColor::None),
            tag("   ", TagColor::Red),
            tag("two\nlines", TagColor::None),
            tag(&"x".repeat(256), TagColor::None),
        ] {
            let error = set_finder_tags(missing, &[bad]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
        let too_many: Vec<_> = (0..65)
            .map(|n| tag(&format!("t{n}"), TagColor::None))
            .collect();
        assert_eq!(
            set_finder_tags(missing, &too_many).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn tags_round_trip_through_the_real_attribute() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("Łódź report.txt");
        std::fs::write(&file, b"fixture").unwrap();
        assert!(finder_tags(&file).unwrap().is_empty());

        let tags = vec![
            FinderTag::standard(TagColor::Red),
            tag("Projekt Łódź", TagColor::Blue),
            tag("Plain", TagColor::None),
            tag("red", TagColor::Green), // same name as the first, ignoring case
        ];
        set_finder_tags(&file, &tags).unwrap();
        assert_eq!(finder_tags(&file).unwrap(), tags[..3]);

        // Spotlight and Finder read the same attribute, so check it directly
        // through the command line tool that ships with macOS.
        let listed = std::process::Command::new("/usr/bin/xattr")
            .arg("-l")
            .arg(&file)
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&listed.stdout).contains(TAGS_ATTRIBUTE));

        set_finder_tags(&file, &[]).unwrap();
        assert!(finder_tags(&file).unwrap().is_empty());
        // Removing what is already gone is not an error.
        set_finder_tags(&file, &[]).unwrap();
    }

    #[test]
    fn tags_on_a_symbolic_link_stay_on_the_link() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&target, b"fixture").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        set_finder_tags(&link, &[FinderTag::standard(TagColor::Green)]).unwrap();
        assert_eq!(finder_tags(&link).unwrap().len(), 1);
        assert!(finder_tags(&target).unwrap().is_empty());
    }

    #[test]
    fn a_damaged_attribute_is_reported_not_ignored() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, b"fixture").unwrap();
        let path = xattr::c_path(&file).unwrap();
        let name = CString::new(TAGS_ATTRIBUTE).unwrap();
        xattr::write_value(&path, &name, b"this is not a property list").unwrap();
        assert_eq!(
            finder_tags(&file).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        for invalid in ["", "Odd\n99", "Name\nextra"] {
            let bytes = tag_plist::encode_string_array(&["Work".into(), invalid.into()]);
            xattr::write_value(&path, &name, &bytes).unwrap();
            assert_eq!(
                finder_tags(&file).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn colors_resolve_through_the_system_palette() {
        assert_eq!(TagColor::None.system_rgb(), None);
        for color in TagColor::ALL {
            assert!(color.system_rgb().is_some(), "{color:?}");
        }
    }
}
