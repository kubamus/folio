//! Bulk rename engine with live preview, conflict detection, cycle-safe
//! execution (via temporary staging names when needed), and undo support.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use crate::operations::{self, Conflict, Operation, Progress, Undo};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CaseMode {
    #[default]
    Keep,
    Lower,
    Upper,
    Title,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BulkRenameRule {
    pub find: String,
    pub replace: String,
    pub prefix: String,
    pub suffix: String,
    pub number_start: Option<u32>,
    pub number_pad: usize,
    pub case_mode: CaseMode,
    pub preserve_extension: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RenameStatus {
    Unchanged,
    Ready,
    Conflict(String),
    Invalid(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenamePreview {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub status: RenameStatus,
}

impl RenamePreview {
    pub fn is_blocked(&self) -> bool {
        matches!(
            self.status,
            RenameStatus::Conflict(_) | RenameStatus::Invalid(_)
        )
    }
}

fn transform_case(text: &str, mode: CaseMode) -> String {
    match mode {
        CaseMode::Keep => text.to_owned(),
        CaseMode::Lower => text.to_lowercase(),
        CaseMode::Upper => text.to_uppercase(),
        CaseMode::Title => {
            let mut result = String::with_capacity(text.len());
            let mut capitalize = true;
            for ch in text.chars() {
                if ch.is_alphanumeric() {
                    if capitalize {
                        result.extend(ch.to_uppercase());
                        capitalize = false;
                    } else {
                        result.extend(ch.to_lowercase());
                    }
                } else {
                    result.push(ch);
                    capitalize = true;
                }
            }
            result
        }
    }
}

fn compute_new_name(old_name: &str, is_dir: bool, index: usize, rule: &BulkRenameRule) -> String {
    let (stem, ext) = if rule.preserve_extension && !is_dir {
        match old_name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s, Some(e)),
            _ => (old_name, None),
        }
    } else {
        (old_name, None)
    };

    let replaced = if rule.find.is_empty() {
        stem.to_owned()
    } else {
        stem.replace(&rule.find, &rule.replace)
    };

    let numbered = if let Some(start) = rule.number_start {
        let value = start.saturating_add(index as u32);
        let width = rule.number_pad.clamp(1, 8);
        format!("{replaced}{value:0width$}")
    } else {
        replaced
    };

    let combined = format!("{}{numbered}{}", rule.prefix, rule.suffix);
    let cased = transform_case(&combined, rule.case_mode);

    match ext {
        Some(ext) => format!("{cased}.{ext}"),
        None => cased,
    }
}

/// Generate a live preview for a list of `(path, is_dir)` pairs, detecting
/// invalid names, intra-batch duplicates, and collisions with existing items
/// outside the rename batch.
pub fn preview(items: &[(PathBuf, bool)], rule: &BulkRenameRule) -> Vec<RenamePreview> {
    let source_set: HashSet<PathBuf> = items.iter().map(|(path, _)| path.clone()).collect();
    let mut target_counts: HashMap<PathBuf, usize> = HashMap::new();
    let mut drafts = Vec::with_capacity(items.len());

    for (index, (source, is_dir)) in items.iter().enumerate() {
        let old_name = source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let new_name = compute_new_name(&old_name, *is_dir, index, rule);
        let parent = source.parent().unwrap_or_else(|| Path::new(""));
        let candidate = operations::child(parent, &OsString::from(&new_name));
        let destination = match &candidate {
            Ok(dest) => {
                *target_counts.entry(dest.clone()).or_insert(0) += 1;
                dest.clone()
            }
            Err(_) => parent.join(&new_name),
        };
        drafts.push((source.clone(), old_name, new_name, destination, candidate));
    }

    drafts
        .into_iter()
        .map(|(source, old_name, new_name, destination, candidate)| {
            let status = if let Err(err) = candidate {
                RenameStatus::Invalid(err.to_string())
            } else if destination == source {
                RenameStatus::Unchanged
            } else if target_counts.get(&destination).copied().unwrap_or(0) > 1 {
                RenameStatus::Conflict("Duplicate target name in batch".into())
            } else if !source_set.contains(&destination)
                && operations::exists(&destination).unwrap_or(false)
            {
                RenameStatus::Conflict("An item with this name already exists".into())
            } else {
                RenameStatus::Ready
            };
            RenamePreview {
                source,
                destination,
                old_name,
                new_name,
                status,
            }
        })
        .collect()
}

/// Apply a validated bulk rename plan. Handles cycles (e.g., swapping `a` and `b`)
/// by moving through temporary names first, and returns undo records in order.
pub fn apply(plan: &[RenamePreview], progress: &Progress) -> io::Result<Vec<Undo>> {
    if let Some(blocked) = plan.iter().find(|item| item.is_blocked()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Cannot rename {}: {:?}", blocked.old_name, blocked.status),
        ));
    }

    let active: Vec<&RenamePreview> = plan
        .iter()
        .filter(|item| item.status == RenameStatus::Ready)
        .collect();
    if active.is_empty() {
        return Ok(Vec::new());
    }

    // Detect if any destination collides with another item's source (cycles/chains).
    let sources: HashSet<&Path> = active.iter().map(|item| item.source.as_path()).collect();
    let needs_staging = active
        .iter()
        .any(|item| sources.contains(item.destination.as_path()));

    let mut undos = Vec::with_capacity(active.len());

    if !needs_staging {
        for item in active {
            let op = Operation::Move {
                from: item.source.clone(),
                to: item.destination.clone(),
            };
            if let Some(outcome) = op.run(Conflict::Ask, progress)?
                && let Some(undo) = outcome.into_undo()
            {
                undos.push(undo);
            }
        }
        return Ok(undos);
    }

    // Two-phase rename for cycles/chains: stage to unique sibling names first.
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(active.len());
    for (idx, item) in active.iter().enumerate() {
        let parent = item
            .source
            .parent()
            .ok_or_else(|| io::Error::other("Missing parent folder"))?;
        let mut nonce = 0u32;
        let temp_path = loop {
            let candidate = parent.join(format!(".folio-rename-{idx}-{nonce}.tmp"));
            if !operations::exists(&candidate)? {
                break candidate;
            }
            nonce += 1;
        };
        let step1 = Operation::Move {
            from: item.source.clone(),
            to: temp_path.clone(),
        };
        step1.run(Conflict::Ask, progress)?;
        staged.push((item.source.clone(), temp_path, item.destination.clone()));
    }

    for (original, temp_path, destination) in staged {
        let step2 = Operation::Move {
            from: temp_path,
            to: destination.clone(),
        };
        step2.run(Conflict::Ask, progress)?;
        // Record inverse directly back to original name so undo restores cleanly.
        let op = Operation::Move {
            from: destination,
            to: original,
        };
        if let Some(undo) = Undo::from_operation(op) {
            undos.push(undo);
        }
    }

    Ok(undos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn bulk_rename_previews_detects_conflicts_and_supports_undo() {
        let dir = tempdir().unwrap();
        let a = dir.path().join("photo_a.jpg");
        let b = dir.path().join("photo_b.jpg");
        let existing = dir.path().join("img_01.jpg");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        fs::write(&existing, b"existing").unwrap();

        let rule = BulkRenameRule {
            find: "photo_".into(),
            replace: "vacation_".into(),
            preserve_extension: true,
            ..Default::default()
        };
        let plan = preview(&[(a.clone(), false), (b.clone(), false)], &rule);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].new_name, "vacation_a.jpg");
        assert_eq!(plan[0].status, RenameStatus::Ready);

        let progress = Progress::default();
        let undos = apply(&plan, &progress).unwrap();
        assert_eq!(undos.len(), 2);
        assert!(dir.path().join("vacation_a.jpg").exists());
        assert!(dir.path().join("vacation_b.jpg").exists());
        assert!(!a.exists());

        for undo in undos.into_iter().rev() {
            undo.apply(&progress).unwrap();
        }
        assert!(a.exists());
        assert!(b.exists());

        // Conflict with existing file
        let conflicting_rule = BulkRenameRule {
            find: "photo_a".into(),
            replace: "img_01".into(),
            preserve_extension: true,
            ..Default::default()
        };
        let conflict_plan = preview(&[(a, false)], &conflicting_rule);
        assert!(matches!(conflict_plan[0].status, RenameStatus::Conflict(_)));
    }

    #[test]
    fn bulk_rename_handles_swap_cycles() {
        let dir = tempdir().unwrap();
        let a = dir.path().join("1.txt");
        let b = dir.path().join("2.txt");
        fs::write(&a, b"first").unwrap();
        fs::write(&b, b"second").unwrap();

        let plan = vec![
            RenamePreview {
                source: a.clone(),
                destination: b.clone(),
                old_name: "1.txt".into(),
                new_name: "2.txt".into(),
                status: RenameStatus::Ready,
            },
            RenamePreview {
                source: b.clone(),
                destination: a.clone(),
                old_name: "2.txt".into(),
                new_name: "1.txt".into(),
                status: RenameStatus::Ready,
            },
        ];
        let progress = Progress::default();
        apply(&plan, &progress).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"second");
        assert_eq!(fs::read(&b).unwrap(), b"first");
    }
}
