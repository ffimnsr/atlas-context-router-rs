//! Shared model-facing text hygiene.
//!
//! Every string that originates from repository content and can reach a model,
//! a hook nudge, or a generated artifact passes through one of these helpers:
//! control characters are stripped, whitespace is collapsed, secrets are
//! redacted strictly before truncation, and shell arguments are gated before
//! being quoted into a suggested command.

/// Strip control characters, collapse horizontal whitespace, and cap length.
///
/// Newlines and tabs are preserved where callers render multi-line text;
/// other control characters become spaces. The cap is applied after collapsing
/// and adds a single `…` marker when truncation occurs.
pub fn sanitize_model_text(input: &str, cap: usize) -> String {
    let mut collapsed = String::with_capacity(input.len().min(cap.saturating_mul(2)));
    let mut last_was_space = false;
    for ch in input.chars() {
        match ch {
            '\n' => {
                collapsed.push('\n');
                last_was_space = false;
            }
            '\t' => {
                if !last_was_space {
                    collapsed.push(' ');
                    last_was_space = true;
                }
            }
            ch if ch.is_control() => {
                if !last_was_space {
                    collapsed.push(' ');
                    last_was_space = true;
                }
            }
            ch if ch.is_whitespace() => {
                if !last_was_space {
                    collapsed.push(' ');
                    last_was_space = true;
                }
            }
            ch => {
                collapsed.push(ch);
                last_was_space = false;
            }
        }
    }
    truncate_with_ellipsis(collapsed.trim(), cap)
}

/// True when `input` can be embedded in a suggested shell command without
/// quoting: ASCII letters, digits, `_`, `.`, `-`, and `/` only.
pub fn is_safe_command_arg(input: &str) -> bool {
    !input.is_empty()
        && input.len() <= 200
        && input
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '/'))
}

/// Redact common secret shapes, then truncate.
///
/// Order is pinned: redaction always happens first so a truncation boundary
/// can never cut a secret into an unredactable fragment.
pub fn redact_secrets_before_truncate(input: &str, cap: usize) -> String {
    let redacted = redact_secrets(input);
    truncate_with_ellipsis(&redacted, cap)
}

fn redact_secrets(input: &str) -> String {
    let mut output = input.to_owned();
    for marker in ["sk-", "ghp_", "gho_", "ghs_", "xoxb-", "xoxp-", "AKIA"] {
        output = redact_prefixed_token(&output, marker);
    }
    output = redact_assignment_values(&output);
    output
}

fn redact_prefixed_token(input: &str, marker: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(index) = rest.find(marker) {
        output.push_str(&rest[..index]);
        let token_start = index;
        let after = &rest[index..];
        let token_len = after
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
            .count();
        if token_len > marker.len() + 4 {
            output.push_str(marker);
            output.push_str("[redacted]");
            rest = &rest[token_start + token_len..];
        } else {
            output.push_str(&rest[index..index + marker.len()]);
            rest = &rest[index + marker.len()..];
        }
    }
    output.push_str(rest);
    output
}

fn redact_assignment_values(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for line in input.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\n', '\r']);
        let newline = &line[trimmed.len()..];
        let Some((key, _value)) = trimmed.split_once('=') else {
            output.push_str(line);
            continue;
        };
        let key_lower = key.trim().to_ascii_lowercase();
        let sensitive = key_lower.contains("token")
            || key_lower.contains("secret")
            || key_lower.contains("password")
            || key_lower.contains("api_key")
            || key_lower.contains("apikey")
            || key_lower.contains("access_key");
        if sensitive {
            output.push_str(key);
            output.push_str("=[redacted]");
            output.push_str(newline);
        } else {
            output.push_str(line);
        }
    }
    output
}

fn truncate_with_ellipsis(input: &str, cap: usize) -> String {
    if cap == 0 {
        return String::new();
    }
    if input.chars().count() <= cap {
        return input.to_owned();
    }
    let keep = cap.saturating_sub(1);
    let mut truncated: String = input.chars().take(keep).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_controls_and_collapses_whitespace() {
        assert_eq!(
            sanitize_model_text("a\u{0}b\t\tc   d\n\n e", 64),
            "a b c d\n\n e"
        );
    }

    #[test]
    fn caps_with_ellipsis_after_collapsing() {
        let out = sanitize_model_text("abcdefghij", 5);
        assert_eq!(out, "abcd…");
        assert_eq!(sanitize_model_text("abcd", 5), "abcd");
    }

    #[test]
    fn safe_command_arg_is_strict() {
        assert!(is_safe_command_arg("src/lib.rs"));
        assert!(!is_safe_command_arg("Widget::render"));
        assert!(!is_safe_command_arg("rm -rf /"));
        assert!(!is_safe_command_arg("a;b"));
        assert!(!is_safe_command_arg("$(id)"));
        assert!(!is_safe_command_arg(""));
    }

    #[test]
    fn redaction_happens_before_truncation() {
        let secret = "sk-abcdefghijklmnop";
        let text = format!("token={secret} rest");
        let out = redact_secrets_before_truncate(&text, 18);
        assert!(
            !out.contains("sk-abcdefgh"),
            "secret fragment leaked: {out}"
        );
        assert!(out.starts_with("token=[redacted]"), "out: {out}");
    }

    #[test]
    fn env_assignment_values_are_redacted() {
        let out = redact_secrets_before_truncate("GITHUB_TOKEN=abcd1234\nOTHER=ok", 200);
        assert_eq!(out, "GITHUB_TOKEN=[redacted]\nOTHER=ok");
    }

    #[test]
    fn prefixed_tokens_are_redacted() {
        let out = redact_secrets_before_truncate("use ghp_abcdefghijklmnop now", 200);
        assert_eq!(out, "use ghp_[redacted] now");
    }
}
