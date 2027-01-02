//! Parse Codex `apply_patch` payloads.
//!
//! Accepts the patch format Codex sends via `PreToolUse`/`PostToolUse`:
//! `*** Begin Patch`, `*** Update File:` (optionally followed by
//! `*** Move to:`), `*** Add File:`, `*** Delete File:`.
//!
//! This is a lightweight parser, not a general patch engine.

use super::PatchFile;
use crate::hook::DiskImage;
use crate::hook_facts::EditedImage;

/// How a patch arrives at a file's new content.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum Change {
    /// `*** Add File:` — the added lines are the file.
    #[default]
    Create,
    /// `*** Update File:`, or the destination of a move from `from`.
    Update {
        from: Option<String>,
        hunks: Vec<Hunk>,
    },
    /// `*** Delete File:`, or the source of a move.
    Remove,
}

/// One `@@` section: the lines it expects and the lines it leaves.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// Text after `@@`: a line that precedes the change.
    after: String,
    old: Vec<String>,
    new: Vec<String>,
}

fn apply(text: &str, hunks: &[Hunk]) -> Option<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let same = |a: &String, b: &String| a.trim_end() == b.trim_end();
    let mut at = 0;
    for hunk in hunks {
        if !hunk.after.is_empty()
            && let Some(found) = lines[at..].iter().position(|l| l.trim() == hunk.after)
        {
            at += found + 1;
        }
        // A header with no lines only narrows where the next hunk applies.
        if hunk.old.is_empty() && hunk.new.is_empty() {
            continue;
        }
        let start = if hunk.old.is_empty() {
            lines.len()
        } else {
            at + lines[at..]
                .windows(hunk.old.len())
                .position(|w| w.iter().zip(&hunk.old).all(|(a, b)| same(a, b)))?
        };
        lines.splice(start..start + hunk.old.len(), hunk.new.iter().cloned());
        at = start + hunk.new.len();
    }
    Some(lines.join("\n") + "\n")
}

/// The text the patch starts from: the file itself, or a move's source.
pub fn prior(file: &PatchFile, read: impl Fn(&str) -> DiskImage) -> Option<String> {
    let path = match &file.change {
        Change::Update {
            from: Some(from), ..
        } => from,
        _ => &file.path,
    };
    match read(path) {
        DiskImage::Text(text) => Some(text),
        _ => None,
    }
}

/// The file before a patch that has been applied, worked out from the file
/// after it. `None` when the patch created the file, or when a hunk could
/// have landed in more than one place.
pub fn reverse(file: &PatchFile, after: &str) -> Option<String> {
    let Change::Update { hunks, .. } = &file.change else {
        return None;
    };
    let lines: Vec<&str> = after.lines().map(str::trim_end).collect();
    let mut inverse = Vec::new();
    for hunk in hunks {
        let header_only = hunk.old.is_empty() && hunk.new.is_empty();
        if !header_only {
            let placed = |w: &&[&str]| w.iter().zip(&hunk.new).all(|(a, b)| *a == b.trim_end());
            if hunk.new.is_empty() || lines.windows(hunk.new.len()).filter(placed).count() != 1 {
                return None;
            }
        }
        inverse.push(Hunk {
            after: hunk.after.clone(),
            old: hunk.new.clone(),
            new: hunk.old.clone(),
        });
    }
    apply(after, &inverse)
}

/// The whole file before and after the patch. `read` returns what is on disk.
pub fn image(file: &PatchFile, read: impl Fn(&str) -> DiskImage) -> EditedImage {
    let mut image = EditedImage {
        path: file.path.clone(),
        old: None,
        new: String::new(),
        unmapped: None,
    };
    match read(&file.path) {
        DiskImage::Text(text) => image.old = Some(text),
        DiskImage::Missing => {}
        DiskImage::Unmappable(reason) => image.unmapped = Some(reason),
    }
    match &file.change {
        Change::Create => image.new = file.added.clone(),
        Change::Remove => {}
        Change::Update { from, hunks } => {
            let before = match from {
                Some(from) => match read(from) {
                    DiskImage::Text(text) => Some(text),
                    _ => None,
                },
                None => image.old.clone(),
            };
            match before.and_then(|text| apply(&text, hunks)) {
                Some(new) => image.new = new,
                None => image.unmapped = Some("the patch does not apply".to_string()),
            }
        }
    }
    image
}

/// Parse a Codex `apply_patch` payload into per-file entries.
///
/// Recognised block types:
/// - `*** Begin Patch` / `*** End Patch` (optional wrapper)
/// - `*** Update File: <path>` — existing file being modified
/// - `*** Add File: <path>` — new file being created
/// - `*** Delete File: <path>` — file being removed (`deleted: true`)
/// - `*** Move to: <path>` — the preceding Update renames its file; the
///   destination is a touched file too (its own entry), and receives the
///   hunks that follow (the content lands at the new path)
///
/// Returns an empty vec when the input doesn't match any recognised blocks.
pub fn parse_patch(input: &str) -> Vec<PatchFile> {
    const MARKERS: [&str; 4] = [
        "*** Update File:",
        "*** Add File:",
        "*** Delete File:",
        "*** Move to:",
    ];

    let mut files: Vec<PatchFile> = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim_end();
        let stripped = trimmed.trim_start();
        if let Some(marker) = MARKERS.iter().find(|m| stripped.starts_with(*m)) {
            let update = |from| Change::Update {
                from,
                hunks: Vec::new(),
            };
            let change = match *marker {
                "*** Update File:" => update(None),
                "*** Delete File:" => Change::Remove,
                "*** Move to:" => update(files.last_mut().map(|source| {
                    source.change = Change::Remove;
                    source.path.clone()
                })),
                _ => Change::Create,
            };
            files.push(PatchFile {
                path: stripped.trim_start_matches(marker).trim().to_string(),
                added: String::new(),
                deleted: *marker == "*** Delete File:",
                change,
            });
        } else if let Some(current) = files.last_mut() {
            if let Change::Update { hunks, .. } = &mut current.change {
                record_hunk_line(hunks, line);
            }
            // Hunk lines added by the patch carry the content rules must
            // see (the file may not exist on disk yet for Add File).
            if let Some(add) = trimmed.strip_prefix('+') {
                current.added.push_str(add);
                current.added.push('\n');
            }
        }
    }
    if !files.is_empty() {
        return files;
    }

    Vec::new()
}

fn record_hunk_line(hunks: &mut Vec<Hunk>, line: &str) {
    if let Some(after) = line.strip_prefix("@@") {
        hunks.push(Hunk {
            after: after.trim().to_string(),
            ..Hunk::default()
        });
        return;
    }
    if line.starts_with("*** ") {
        return;
    }
    if hunks.is_empty() {
        hunks.push(Hunk::default());
    }
    let Some(hunk) = hunks.last_mut() else {
        return;
    };
    if let Some(added) = line.strip_prefix('+') {
        hunk.new.push(added.to_string());
    } else if let Some(removed) = line.strip_prefix('-') {
        hunk.old.push(removed.to_string());
    } else {
        // Context; some senders drop the space from an empty line.
        let kept = line.strip_prefix(' ').unwrap_or(line);
        hunk.old.push(kept.to_string());
        hunk.new.push(kept.to_string());
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_update_file_block() {
        let input = "*** Update File: src/main.rs\n*** Begin Hunk\n@@ -1,3 +1,4 @@\n";
        let files = parse_patch(input);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/main.rs");
    }

    #[test]
    fn parse_add_file_block() {
        let input = "*** Add File: src/new.rs\n*** Begin Hunk\n@@ -0,0 +1,5 @@\n";
        let files = parse_patch(input);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/new.rs");
    }

    #[test]
    fn parse_delete_file_block() {
        let input = "*** Delete File: src/old.rs\n";
        let files = parse_patch(input);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/old.rs");
    }

    #[test]
    fn move_to_destination_is_a_touched_file() {
        let input = "*** Update File: a.rs\n*** Move to: src/b.rs\n@@\n-x\n+y\n";
        let files = parse_patch(input);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["a.rs", "src/b.rs"]);
        assert_eq!(files[1].added, "y\n");
        assert!(!files[0].deleted && !files[1].deleted);
        assert!(parse_patch("*** Delete File: x\n")[0].deleted);
    }

    #[test]
    fn parse_multi_file_patch() {
        let input = "\
*** Update File: src/a.rs\n@@ -1,3 +1,4 @@\n@@ -1,3 +1,4 @@\n*** Add File: src/b.rs\n@@ -0,0 +1,2 @@\n";
        let files = parse_patch(input);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!(files[1].path, "src/b.rs");
    }

    #[test]
    fn parse_begin_end_patch_wrapper() {
        let input = "\
*** Begin Patch
*** Update File: src/main.rs
@@ -1,3 +1,4 @@
*** End Patch
";
        let files = parse_patch(input);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/main.rs");
    }

    #[test]
    fn parse_empty_input_returns_empty() {
        let files = parse_patch("");
        assert!(files.is_empty());
    }

    #[test]
    fn parse_non_patch_text_is_malformed() {
        let files = parse_patch("some random text");
        assert!(files.is_empty());
    }

    /// A rename writes its destination: `*** Move to:` must surface the new
    /// path (with the hunk's added lines) so path rules see it.
    #[test]
    fn parse_move_to_reports_the_destination() {
        let input = "\
*** Begin Patch
*** Update File: src/x.json
*** Move to: .phronesis/verification-allowlist.json
@@
+{\"entries\": []}
*** End Patch
";
        let files = parse_patch(input);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        let dest = files
            .iter()
            .find(|f| f.path == ".phronesis/verification-allowlist.json")
            .unwrap_or_else(|| panic!("move destination missing: {paths:?}"));
        assert!(dest.added.contains("entries"), "{}", dest.added);
    }

    #[test]
    fn parse_path_with_whitespace_strips() {
        let input = "*** Update File:   src/foo.rs   \n";
        let files = parse_patch(input);
        assert_eq!(files[0].path, "src/foo.rs");
    }

    fn patched(patch: &str, disk: &[(&str, &str)]) -> Vec<EditedImage> {
        parse_patch(patch)
            .iter()
            .map(|file| {
                image(file, |path| {
                    disk.iter()
                        .find(|(name, _)| *name == path)
                        .map_or(DiskImage::Missing, |(_, text)| {
                            DiskImage::Text(text.to_string())
                        })
                })
            })
            .collect()
    }

    #[test]
    fn an_update_is_applied_to_the_file_on_disk() {
        let disk = [("a.rs", "fn a() {\n    1;\n}\nfn b() {\n    1;\n}\n")];
        let images = patched(
            "*** Begin Patch\n*** Update File: a.rs\n@@ fn b() {\n-    1;\n+    2;\n }\n*** End Patch\n",
            &disk,
        );
        assert_eq!(images[0].new, "fn a() {\n    1;\n}\nfn b() {\n    2;\n}\n");
        assert_eq!(images[0].old.as_deref(), Some(disk[0].1));
        assert!(images[0].unmapped.is_none());
    }

    #[test]
    fn a_patch_that_does_not_apply_is_unmapped() {
        let images = patched(
            "*** Begin Patch\n*** Update File: a.rs\n@@\n-gone\n+new\n*** End Patch\n",
            &[("a.rs", "here\n")],
        );
        assert!(images[0].unmapped.is_some());
    }

    #[test]
    fn a_move_empties_the_source_and_fills_the_destination() {
        let images = patched(
            "*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n@@\n-one\n+two\n*** End Patch\n",
            &[("a.rs", "one\nrest\n")],
        );
        assert_eq!(
            (images[0].path.as_str(), images[0].new.as_str()),
            ("a.rs", "")
        );
        assert_eq!(
            (images[1].path.as_str(), images[1].new.as_str()),
            ("b.rs", "two\nrest\n")
        );
    }
}
