//! Reader and writer for the binary property list that holds Finder tags.
//!
//! macOS keeps an item's tags in the extended attribute
//! `com.apple.metadata:_kMDItemUserTags` as a binary property list that is an
//! array of strings. Only that shape is supported, so no property list library
//! is needed and anything else is rejected instead of guessed at.
//!
//! This file uses only `std` so that its tests do not depend on macOS.

const MAGIC: &[u8; 8] = b"bplist00";
const TRAILER_LEN: usize = 32;
/// Far more than anyone tags a file with. Bounds what a damaged or hostile
/// attribute can make the reader allocate.
const MAX_ITEMS: usize = 256;

// Marker byte high nibbles, from the binary property list format.
const INTEGER: u8 = 0x1;
const ASCII_STRING: u8 = 0x5;
const UTF16_STRING: u8 = 0x6;
const UTF8_STRING: u8 = 0x7;
const ARRAY: u8 = 0xA;

/// The strings of a binary property list whose top object is an array of
/// strings, or `None` for any other content.
pub(super) fn decode_string_array(data: &[u8]) -> Option<Vec<String>> {
    if data.len() < MAGIC.len() + TRAILER_LEN || &data[..MAGIC.len()] != MAGIC {
        return None;
    }
    let trailer = &data[data.len() - TRAILER_LEN..];
    let offset_size = usize::from(trailer[6]);
    let reference_size = usize::from(trailer[7]);
    let object_count = usize::try_from(big_endian(&trailer[8..16])?).ok()?;
    let top_object = usize::try_from(big_endian(&trailer[16..24])?).ok()?;
    let table_start = usize::try_from(big_endian(&trailer[24..32])?).ok()?;
    if !(1..=8).contains(&offset_size)
        || !(1..=8).contains(&reference_size)
        || object_count == 0
        || object_count > MAX_ITEMS + 1
        || top_object >= object_count
    {
        return None;
    }
    let table_end = table_start.checked_add(object_count.checked_mul(offset_size)?)?;
    if table_start < MAGIC.len() || table_end > data.len() - TRAILER_LEN {
        return None;
    }
    let table = &data[table_start..table_end];
    let object_offset = |index: usize| -> Option<usize> {
        let entry = table.get(index * offset_size..(index + 1) * offset_size)?;
        let offset = usize::try_from(big_endian(entry)?).ok()?;
        (offset >= MAGIC.len() && offset < table_start).then_some(offset)
    };

    let array_offset = object_offset(top_object)?;
    let (kind, length, header) = read_marker(data, array_offset)?;
    if kind != ARRAY || length > MAX_ITEMS {
        return None;
    }
    let references = data
        .get(array_offset + header..array_offset + header + length.checked_mul(reference_size)?)?;
    references
        .chunks_exact(reference_size)
        .map(|reference| {
            let index = usize::try_from(big_endian(reference)?).ok()?;
            if index >= object_count {
                return None;
            }
            read_string(data, object_offset(index)?, table_start)
        })
        .collect()
}

/// A binary property list holding `items` as an array of strings.
pub(super) fn encode_string_array(items: &[String]) -> Vec<u8> {
    let object_count = items.len() + 1;
    let reference_size = if object_count <= 256 { 1 } else { 2 };

    let mut objects = MAGIC.to_vec();
    let mut offsets = vec![objects.len()];
    push_marker(&mut objects, ARRAY, items.len());
    for index in 1..=items.len() {
        objects
            .extend_from_slice(&index.to_be_bytes()[usize::BITS as usize / 8 - reference_size..]);
    }
    for item in items {
        offsets.push(objects.len());
        if item.is_ascii() {
            push_marker(&mut objects, ASCII_STRING, item.len());
            objects.extend_from_slice(item.as_bytes());
        } else {
            let units: Vec<u16> = item.encode_utf16().collect();
            push_marker(&mut objects, UTF16_STRING, units.len());
            for unit in units {
                objects.extend_from_slice(&unit.to_be_bytes());
            }
        }
    }

    let table_start = objects.len();
    let offset_size = match table_start {
        0..=0xFF => 1,
        0x100..=0xFFFF => 2,
        _ => 4,
    };
    for offset in offsets {
        objects.extend_from_slice(&offset.to_be_bytes()[usize::BITS as usize / 8 - offset_size..]);
    }
    // Five unused bytes, the sort version, then the sizes and the three counts.
    objects.extend_from_slice(&[0; 6]);
    objects.push(offset_size as u8);
    objects.push(reference_size as u8);
    objects.extend_from_slice(&(object_count as u64).to_be_bytes());
    objects.extend_from_slice(&0u64.to_be_bytes());
    objects.extend_from_slice(&(table_start as u64).to_be_bytes());
    objects
}

/// Write a marker byte and, from 15 up, the length as an integer object.
fn push_marker(out: &mut Vec<u8>, kind: u8, length: usize) {
    if length < 15 {
        out.push(kind << 4 | length as u8);
        return;
    }
    out.push(kind << 4 | 0xF);
    if length <= 0xFF {
        out.extend_from_slice(&[INTEGER << 4, length as u8]);
    } else if length <= 0xFFFF {
        out.push(INTEGER << 4 | 1);
        out.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        out.push(INTEGER << 4 | 2);
        out.extend_from_slice(&(length as u32).to_be_bytes());
    }
}

/// The type nibble, the item count and the number of header bytes of the
/// object at `offset`.
fn read_marker(data: &[u8], offset: usize) -> Option<(u8, usize, usize)> {
    let marker = *data.get(offset)?;
    let (kind, short_length) = (marker >> 4, usize::from(marker & 0xF));
    if short_length != 0xF {
        return Some((kind, short_length, 1));
    }
    let integer_marker = *data.get(offset + 1)?;
    let width = match integer_marker {
        marker if marker >> 4 == INTEGER && marker & 0xF <= 3 => 1usize << (marker & 0xF),
        _ => return None,
    };
    let length = big_endian(data.get(offset + 2..offset + 2 + width)?)?;
    Some((kind, usize::try_from(length).ok()?, 2 + width))
}

/// The string object at `offset`. Its content must end before `limit`.
fn read_string(data: &[u8], offset: usize, limit: usize) -> Option<String> {
    let (kind, length, header) = read_marker(data, offset)?;
    let width = if kind == UTF16_STRING { 2 } else { 1 };
    let start = offset + header;
    let end = start.checked_add(length.checked_mul(width)?)?;
    if end > limit {
        return None;
    }
    let bytes = &data[start..end];
    match kind {
        ASCII_STRING | UTF8_STRING => String::from_utf8(bytes.to_vec()).ok(),
        UTF16_STRING => {
            let (pairs, _) = bytes.as_chunks::<2>();
            let units: Vec<u16> = pairs.iter().map(|pair| u16::from_be_bytes(*pair)).collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

fn big_endian(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0, |value, &byte| value << 8 | u64::from(byte)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn one_tag_matches_the_layout_that_plutil_writes() {
        let expected: &[u8] = &[
            // "bplist00"
            0x62, 0x70, 0x6C, 0x69, 0x73, 0x74, 0x30, 0x30, // array of one object
            0xA1, 0x01, // ASCII string "Red\n6"
            0x55, b'R', b'e', b'd', b'\n', b'6', // offsets of both objects
            0x08, 0x0A, // trailer
            0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0x10,
        ];
        assert_eq!(encode_string_array(&strings(&["Red\n6"])), expected);
        assert_eq!(decode_string_array(expected), Some(strings(&["Red\n6"])));
    }

    #[test]
    fn matches_a_list_written_by_an_independent_encoder() {
        // Written by Python's plistlib in its binary format: one ASCII tag, one
        // UTF-16 tag and one tag long enough to need the integer length form.
        let written: &[u8] = &[
            0x62, 0x70, 0x6C, 0x69, 0x73, 0x74, 0x30, 0x30, 0xA3, 0x01, 0x02, 0x03, 0x55, 0x52,
            0x65, 0x64, 0x0A, 0x36, 0x66, 0x01, 0x41, 0x00, 0xF3, 0x00, 0x64, 0x01, 0x7A, 0x00,
            0x0A, 0x00, 0x32, 0x5F, 0x10, 0x14, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78,
            0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x78, 0x08, 0x0C,
            0x12, 0x1F, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x36,
        ];
        let items = strings(&["Red\n6", "Łódź\n2", &"x".repeat(20)]);
        assert_eq!(decode_string_array(written), Some(items.clone()));
        assert_eq!(encode_string_array(&items), written);
    }

    #[test]
    fn text_survives_a_round_trip() {
        let long_ascii = "a long tag name that needs the integer length form".to_owned();
        let very_long = "x".repeat(300);
        let cases = [
            strings(&[]),
            strings(&["Red\n6", "Work", "Project 2026\n4"]),
            strings(&["Łódź\n2", "日本語", "emoji 🔖\n5"]),
            vec![long_ascii, "Łódź".repeat(10), very_long],
        ];
        for case in cases {
            let encoded = encode_string_array(&case);
            assert_eq!(decode_string_array(&encoded), Some(case));
        }
    }

    #[test]
    fn many_tags_use_two_byte_references() {
        let many: Vec<String> = (0..MAX_ITEMS).map(|index| format!("tag {index}")).collect();
        let encoded = encode_string_array(&many);
        assert_eq!(decode_string_array(&encoded), Some(many));
    }

    #[test]
    fn damaged_data_is_rejected_without_panicking() {
        let valid = encode_string_array(&strings(&["Red\n6", "Łódź"]));
        assert_eq!(decode_string_array(&[]), None);
        assert_eq!(
            decode_string_array(b"not a property list at all, but long enough"),
            None
        );
        for length in 0..valid.len() {
            assert_eq!(decode_string_array(&valid[..length]), None, "{length}");
        }
        // Flip every byte in turn. Anything may come back, but never a panic.
        for index in 0..valid.len() {
            for replacement in [0x00, 0x7F, 0xFF] {
                let mut damaged = valid.clone();
                damaged[index] = replacement;
                let _ = decode_string_array(&damaged);
            }
        }
    }

    #[test]
    fn objects_other_than_a_string_array_are_rejected() {
        // The top object is a string, not an array.
        let mut text = MAGIC.to_vec();
        text.extend_from_slice(&[0x53, b'a', b'b', b'c', 0x08]);
        text.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1]);
        text.extend_from_slice(&[0; 8]);
        text.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 12]);
        assert_eq!(decode_string_array(&text), None);
    }
}
