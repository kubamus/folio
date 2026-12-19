//! Parsing and wording for what the permission and attribute inspector reads.
//!
//! Everything here works on plain values, so the tests do not depend on a Mac.

/// Who an access control entry applies to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AclPrincipal {
    User,
    Group,
    /// Any other kind of principal that the system reports.
    Other(String),
}

/// Whether an access control entry grants or refuses its rights.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AclAction {
    Allow,
    Deny,
    /// The system wrote an action that Folio does not know.
    Unknown,
}

/// One entry of an item's access control list, in the order the system
/// evaluates them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AclEntry {
    pub principal: AclPrincipal,
    /// The account name. Empty when the system cannot resolve the account.
    pub name: String,
    /// The numeric user or group id, when the system reports one.
    pub id: Option<u32>,
    pub action: AclAction,
    /// What the entry covers, such as `read`, `write` or `delete`.
    pub rights: Vec<String>,
    /// How the entry reaches items inside a folder, such as `file_inherit`.
    pub inheritance: Vec<String>,
}

impl AclEntry {
    /// One line for a Properties row, such as
    /// `user fred: allow read, write (file_inherit)`.
    pub fn summary(&self) -> String {
        let kind = match &self.principal {
            AclPrincipal::User => "user",
            AclPrincipal::Group => "group",
            AclPrincipal::Other(kind) => kind,
        };
        let who = match (self.name.is_empty(), self.id) {
            (false, _) => self.name.clone(),
            (true, Some(id)) => format!("id {id}"),
            (true, None) => "unknown account".to_owned(),
        };
        let action = match self.action {
            AclAction::Allow => "allow",
            AclAction::Deny => "deny",
            AclAction::Unknown => "unknown action",
        };
        let mut text = format!("{kind} {who}: {action} {}", self.rights.join(", "));
        if !self.inheritance.is_empty() {
            text.push_str(&format!(" ({})", self.inheritance.join(", ")));
        }
        text
    }
}

/// Words in an entry's last field that describe inheritance, not a right.
const INHERITANCE_WORDS: [&str; 5] = [
    "inherited",
    "file_inherit",
    "directory_inherit",
    "limit_inherit",
    "only_inherit",
];

/// Parse the text that `acl_to_text` writes for an extended ACL:
/// a `!#acl 1` header, then one `kind:uuid:name:id:action:rights` line per
/// entry. Lines that do not fit are kept as entries of an unknown kind, so the
/// user still sees that they exist.
pub(super) fn parse_acl_text(text: &str) -> Vec<AclEntry> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('!'))
        .map(|line| parse_acl_line(line).unwrap_or_else(|| unparsed_entry(line)))
        .collect()
}

fn parse_acl_line(line: &str) -> Option<AclEntry> {
    // A name may contain a colon, so take the fixed fields from both ends.
    let (kind, rest) = line.split_once(':')?;
    let mut tail = rest.rsplitn(3, ':');
    let permissions = tail.next()?;
    let action = tail.next()?;
    let (uuid_and_name, id) = tail.next()?.rsplit_once(':')?;
    let (_, name) = uuid_and_name.split_once(':')?;

    let (inheritance, rights): (Vec<&str>, Vec<&str>) = permissions
        .split(',')
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .partition(|word| INHERITANCE_WORDS.contains(word));
    Some(AclEntry {
        principal: match kind {
            "user" => AclPrincipal::User,
            "group" => AclPrincipal::Group,
            other => AclPrincipal::Other(other.to_owned()),
        },
        name: name.to_owned(),
        id: id.parse().ok(),
        action: match action {
            "allow" => AclAction::Allow,
            "deny" => AclAction::Deny,
            _ => AclAction::Unknown,
        },
        rights: rights.into_iter().map(str::to_owned).collect(),
        inheritance: inheritance.into_iter().map(str::to_owned).collect(),
    })
}

fn unparsed_entry(line: &str) -> AclEntry {
    AclEntry {
        principal: AclPrincipal::Other("entry".into()),
        name: line.to_owned(),
        id: None,
        action: AclAction::Unknown,
        rights: Vec::new(),
        inheritance: Vec::new(),
    }
}

/// Where a file came from, as recorded in its `com.apple.quarantine` attribute.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuarantineInfo {
    /// The program that downloaded or received the file, such as `Safari`.
    pub agent: Option<String>,
    /// Seconds since 1970-01-01 UTC at which the file was quarantined.
    pub quarantined_at: Option<u64>,
    /// The raw flag bits. Gatekeeper decides what they mean.
    pub flags: u32,
}

/// Parse `flags;timestamp;agent;uuid`, where the first two fields are
/// hexadecimal and the later ones may be missing.
pub(super) fn parse_quarantine(value: &str) -> Option<QuarantineInfo> {
    let mut fields = value.trim_end_matches('\0').split(';');
    let flags = u32::from_str_radix(fields.next()?.trim(), 16).ok()?;
    let quarantined_at = fields
        .next()
        .and_then(|field| u64::from_str_radix(field.trim(), 16).ok());
    let agent = fields
        .next()
        .map(str::trim)
        .filter(|agent| !agent.is_empty())
        .map(str::to_owned);
    Some(QuarantineInfo {
        agent,
        quarantined_at,
        flags,
    })
}

/// The permission bits as `rwxr-xr-x`, with `s`, `S`, `t` and `T` for the
/// set-user-id, set-group-id and sticky bits as `ls -l` shows them.
pub(super) fn permission_string(mode: u32) -> String {
    let bit = |mask: u32, letter: char| if mode & mask != 0 { letter } else { '-' };
    let execute = |run: u32, special: u32, with: char, without: char| match (
        mode & run != 0,
        mode & special != 0,
    ) {
        (true, true) => with,
        (false, true) => without,
        (true, false) => 'x',
        (false, false) => '-',
    };
    [
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        execute(0o100, 0o4000, 's', 'S'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        execute(0o010, 0o2000, 's', 'S'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        execute(0o001, 0o1000, 't', 'T'),
    ]
    .iter()
    .collect()
}

/// The BSD file flags that Finder, Spotlight or the system itself sets, by the
/// names that `chflags` uses. Bits that are not listed are left out.
pub(super) fn flag_names(flags: u32) -> Vec<&'static str> {
    const NAMES: [(u32, &str); 14] = [
        (0x0000_0001, "nodump"),
        (0x0000_0002, "locked (uchg)"),
        (0x0000_0004, "append-only"),
        (0x0000_0008, "opaque"),
        (0x0000_0020, "compressed"),
        (0x0000_0080, "protected data vault"),
        (0x0000_8000, "hidden"),
        (0x0001_0000, "archived"),
        (0x0002_0000, "system-locked (schg)"),
        (0x0004_0000, "system append-only"),
        (0x0008_0000, "restricted (SIP)"),
        (0x0010_0000, "no unlink"),
        (0x0080_0000, "firmlink"),
        (0x4000_0000, "online-only"),
    ];
    NAMES
        .iter()
        .filter(|(mask, _)| flags & mask != 0)
        .map(|(_, name)| *name)
        .collect()
}

/// What a well-known extended attribute is for, in words for the user.
pub(super) fn describe_attribute(name: &str) -> Option<&'static str> {
    Some(match name {
        "com.apple.quarantine" => "Downloaded from outside this Mac; Gatekeeper checks it",
        "com.apple.provenance" => "Records which app created the item",
        "com.apple.FinderInfo" => "Finder flags, color label and package marker",
        "com.apple.ResourceFork" => "Resource fork",
        "com.apple.metadata:_kMDItemUserTags" => "Finder tags",
        "com.apple.metadata:kMDItemFinderComment" => "Finder comment",
        "com.apple.metadata:kMDItemWhereFroms" => "Where the file was downloaded from",
        "com.apple.metadata:com_apple_backup_excludeItem" => "Excluded from Time Machine",
        "com.apple.lastuseddate#PS" => "When the item was last opened",
        "com.apple.macl" => "Apps that the user allowed to open this item",
        "com.apple.TextEncoding" => "Text encoding",
        "com.apple.decmpfs" => "Transparent file compression",
        _ => return None,
    })
}

/// A byte count in words, such as `58 bytes` or `1.5 KB`.
pub(super) fn byte_count(bytes: u64) -> String {
    match bytes {
        1 => "1 byte".to_owned(),
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acl_text_from_the_system_becomes_entries() {
        let text = "!#acl 1\n\
            user:FFFFEEEE-DDDD-CCCC-BBBB-AAAA000001F5:fred:501:allow:read,write,file_inherit\n\
            group:ABCDEFAB-CDEF-ABCD-EFAB-CDEF0000000C:everyone:12:deny:delete\n";
        let entries = parse_acl_text(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].principal, AclPrincipal::User);
        assert_eq!(entries[0].name, "fred");
        assert_eq!(entries[0].id, Some(501));
        assert_eq!(entries[0].action, AclAction::Allow);
        assert_eq!(entries[0].rights, ["read", "write"]);
        assert_eq!(entries[0].inheritance, ["file_inherit"]);
        assert_eq!(entries[1].principal, AclPrincipal::Group);
        assert_eq!(entries[1].action, AclAction::Deny);
        assert_eq!(entries[1].summary(), "group everyone: deny delete");
        assert_eq!(
            entries[0].summary(),
            "user fred: allow read, write (file_inherit)"
        );
    }

    #[test]
    fn account_names_may_contain_colons_and_may_be_missing() {
        let entries = parse_acl_text(
            "user:11111111-2222-3333-4444-555555555555:ad:fred:77:allow:read\n\
             user:11111111-2222-3333-4444-555555555555::88:allow:read\n",
        );
        assert_eq!(entries[0].name, "ad:fred");
        assert_eq!(entries[0].id, Some(77));
        assert_eq!(entries[1].name, "");
        assert_eq!(entries[1].summary(), "user id 88: allow read");
    }

    #[test]
    fn lines_that_do_not_fit_are_kept_visible() {
        let entries = parse_acl_text("!#acl 1\nsomething unexpected\n\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].action, AclAction::Unknown);
        assert_eq!(entries[0].name, "something unexpected");
        assert!(parse_acl_text("").is_empty());
    }

    #[test]
    fn quarantine_names_the_downloading_app() {
        let info =
            parse_quarantine("0083;5f3d6c4a;Safari;1A2B3C4D-0000-1111-2222-333344445555").unwrap();
        assert_eq!(info.agent.as_deref(), Some("Safari"));
        assert_eq!(info.quarantined_at, Some(0x5f3d_6c4a));
        assert_eq!(info.flags, 0x83);
        let bare = parse_quarantine("0001;;;").unwrap();
        assert_eq!((bare.agent, bare.quarantined_at), (None, None));
        assert_eq!(parse_quarantine("not hex"), None);
        assert_eq!(parse_quarantine(""), None);
    }

    #[test]
    fn permissions_read_like_ls() {
        assert_eq!(permission_string(0o755), "rwxr-xr-x");
        assert_eq!(permission_string(0o640), "rw-r-----");
        assert_eq!(permission_string(0o4755), "rwsr-xr-x");
        assert_eq!(permission_string(0o4644), "rwSr--r--");
        assert_eq!(permission_string(0o2755), "rwxr-sr-x");
        assert_eq!(permission_string(0o1777), "rwxrwxrwt");
        assert_eq!(permission_string(0o1776), "rwxrwxrwT");
        assert_eq!(permission_string(0), "---------");
    }

    #[test]
    fn flags_use_chflags_words() {
        assert_eq!(flag_names(0), Vec::<&str>::new());
        assert_eq!(flag_names(0x8020), ["compressed", "hidden"]);
        assert_eq!(flag_names(0x4000_0002), ["locked (uchg)", "online-only"]);
    }

    #[test]
    fn sizes_and_attributes_have_words() {
        assert_eq!(byte_count(1), "1 byte");
        assert_eq!(byte_count(58), "58 bytes");
        assert_eq!(byte_count(1536), "1.5 KB");
        assert_eq!(byte_count(3 * 1_048_576), "3.0 MB");
        assert!(describe_attribute("com.apple.quarantine").is_some());
        assert!(describe_attribute("user.custom").is_none());
    }
}
