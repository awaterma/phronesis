//! Markdown-to-rule extraction. Depends only on the engine types.

use phr::Action;
use phr::Condition;
use phr::Rule;

/// Per-line classification produced by [`classify_md_line`].
enum MdLineKind {
    /// A `## <section>` heading — caller should update the current-section state.
    Section(String),
    /// A `### <title>` heading inside an anti-patterns section with a long enough title.
    /// The text has already been formatted as `"Avoid: <title>"`.
    AntiPattern(String),
    /// A recognized callout (`**Problem**:`, `**Pattern**:`, etc.) with text ≥ 10 chars.
    Callout(String),
    /// A directive bullet (`Avoid`, `Never`, `Prefer`, `❌`, etc.) with text ≥ 10 chars.
    Directive(String),
}

/// Classify a single trimmed markdown line (outside a code fence) into an
/// [`MdLineKind`], or return `None` for lines that produce no rule.
///
/// The `in_anti_patterns` flag indicates whether the enclosing `##` section
/// is an anti-patterns section; it governs `### ` sub-heading handling.
/// Fence and current-section state are the caller's responsibility.
fn classify_md_line(trimmed: &str, in_anti_patterns: bool) -> Option<MdLineKind> {
    if let Some(section) = trimmed.strip_prefix("## ") {
        return Some(MdLineKind::Section(section.trim().to_string()));
    }

    if let Some(sub) = trimmed.strip_prefix("### ") {
        if in_anti_patterns {
            let title = strip_numbered_prefix(sub.trim());
            if title.len() >= 5 {
                return Some(MdLineKind::AntiPattern(format!("Avoid: {}", title)));
            }
        }
        return None;
    }

    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    if let Some((_kind, text)) = parse_callout(trimmed) {
        return if text.len() >= 10 {
            Some(MdLineKind::Callout(text.to_string()))
        } else {
            None
        };
    }

    if let Some(constraint_text) = strip_directive_prefix(trimmed)
        && constraint_text.len() >= 10
    {
        return Some(MdLineKind::Directive(constraint_text.to_string()));
    }

    None
}

/// Extract enforceable rules from a markdown document.
///
/// Recognizes:
/// - Directive bullets: `- Avoid X`, `- Never Y`, `- Prefer Z`, `- ❌ ...`, etc.
/// - Callout lines: `**Problem**: ...`, `**Pattern**: ...`, `**Anti-Pattern**: ...`
/// - Subsection titles inside a `## Anti-Patterns` section (e.g., `### 3. Overusing unwrap()`)
///
/// Skips content inside fenced code blocks to avoid false positives from code comments.
/// Tracks the enclosing `##` section so each rule is tagged with its category.
pub fn extract_rules_from_markdown(content: &str, source_file: &str) -> Vec<Rule> {
    let source_slug = slugify(
        source_file
            .rsplit('/')
            .next()
            .unwrap_or(source_file)
            .trim_end_matches(".md"),
    );

    let rules: Vec<Rule> = {
        let mut rules = Vec::new();
        let mut in_code_fence = false;
        let mut current_section: Option<String> = None;

        for line in content.lines() {
            let trimmed = line.trim();

            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_code_fence = !in_code_fence;
                continue;
            }
            if in_code_fence {
                continue;
            }

            if let Some(kind) = classify_md_line(
                trimmed,
                section_is_anti_patterns(current_section.as_deref()),
            ) {
                match kind {
                    MdLineKind::Section(s) => current_section = Some(s),
                    MdLineKind::AntiPattern(text) => {
                        rules.push(make_rule(ExtractedRuleInput {
                            source_slug: &source_slug,
                            idx: rules.len() + 1,
                            source_file,
                            section: current_section.as_deref(),
                            text: &text,
                        }));
                    }
                    MdLineKind::Callout(text) => {
                        rules.push(make_rule(ExtractedRuleInput {
                            source_slug: &source_slug,
                            idx: rules.len() + 1,
                            source_file,
                            section: current_section.as_deref(),
                            text: &text,
                        }));
                    }
                    MdLineKind::Directive(text) => {
                        rules.push(make_rule(ExtractedRuleInput {
                            source_slug: &source_slug,
                            idx: rules.len() + 1,
                            source_file,
                            section: current_section.as_deref(),
                            text: &text,
                        }));
                    }
                }
            }
        }

        rules
    };

    rules
}

struct ExtractedRuleInput<'a> {
    source_slug: &'a str,
    idx: usize,
    source_file: &'a str,
    section: Option<&'a str>,
    text: &'a str,
}

fn make_rule(input: ExtractedRuleInput<'_>) -> Rule {
    let id = match input.section {
        Some(s) => format!("{}-{}-{}", input.source_slug, slugify(s), input.idx),
        None => format!("{}-{}", input.source_slug, input.idx),
    };
    let mut condition_args = vec![input.source_file.to_string()];
    if let Some(s) = input.section {
        condition_args.push(s.to_string());
    }
    // SPEC-extract-rules-defaults (scoped slice for 0.14.0):
    // - Default action is `warn` (constraint_warning), not `block`. Block was
    //   too sharp for advisory pattern reminders — every pre-check fired every
    //   rule in a section context simultaneously, blocking the model.
    // - The bracketed `[<kind>]` prefix is stripped from the user-facing
    //   message; it was an extraction-time discriminator that leaked into
    //   the sentence the model reads at hook time.
    Rule {
        id,
        priority: 5,
        conditions: vec![Condition {
            predicate: "markdown_rule".to_string(),
            args: condition_args,
            script: None,
        }],
        actions: vec![Action {
            action_type: "constraint_warning".to_string(),
            params: vec![input.text.to_string()],
            data: None,
        }],
    }
}

fn slugify(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'A'..='Z' => c.to_ascii_lowercase(),
            'a'..='z' | '0'..='9' => c,
            _ => '-',
        })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn section_is_anti_patterns(section: Option<&str>) -> bool {
    section
        .map(|s| {
            let lower = s.to_ascii_lowercase();
            lower.contains("anti-pattern") || lower.contains("antipattern")
        })
        .unwrap_or(false)
}

fn strip_numbered_prefix(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 && i < bytes.len() && (bytes[i] == b'.' || bytes[i] == b')') {
        i += 1;
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        &s[i..]
    } else {
        s
    }
}

/// Recognize callout-style lines used in coding standards docs.
/// Returns (kind, text) where kind tags the rule for downstream consumers.
pub fn parse_callout(line: &str) -> Option<(&'static str, &str)> {
    let stripped = line.trim_start_matches(['-', ' ']).trim_start();
    let callouts: &[(&str, &str)] = &[
        ("**Problem**:", "problem"),
        ("**Anti-Pattern**:", "anti_pattern"),
        ("**Anti-pattern**:", "anti_pattern"),
        ("**Pattern**:", "pattern"),
        ("**Recommendation**:", "pattern"),
        ("**Use Case**:", "context"),
    ];
    for (prefix, kind) in callouts {
        if let Some(rest) = stripped.strip_prefix(prefix) {
            let text = rest.trim_start_matches([' ', '*']).trim();
            if !text.is_empty() {
                return Some((kind, text));
            }
        }
    }
    None
}

/// Strip a leading directive marker (Avoid, Don't, Never, Prefer, Always, Use, ❌) from a line.
///
/// Requires a non-alphanumeric character to follow the directive word so that
/// `Use` does not match `Useful` and `Never` does not match `Nevertheless`.
pub fn strip_directive_prefix(line: &str) -> Option<&str> {
    let prefixes = [
        "- \u{274c}",
        "\u{274c}",
        "- **Avoid",
        "- Avoid",
        "Avoid",
        "- **Don't",
        "- Don't",
        "Don't",
        "- **Never",
        "- Never",
        "Never",
        "- **Prefer",
        "- Prefer",
        "Prefer",
        "- **Always",
        "- Always",
        "Always",
        "- **Use",
        "- Use",
    ];

    for prefix in &prefixes {
        if let Some(rest) = line.strip_prefix(prefix) {
            // Require a word boundary after alphabetic directive words to avoid
            // matching e.g. "Useful" via the "Use" prefix.
            let last_alpha = prefix.chars().last().is_some_and(|c| c.is_alphanumeric());
            if last_alpha {
                let next_alpha = rest.chars().next().is_some_and(|c| c.is_alphanumeric());
                if next_alpha {
                    continue;
                }
            }
            let rest = rest
                .trim_start_matches([' ', '-', ':', '\u{2014}', '*'])
                .trim();
            if !rest.is_empty() {
                return Some(rest);
            }
        }
    }

    None
}
