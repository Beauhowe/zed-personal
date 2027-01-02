use acp_thread::{ToolCall, ToolCallContent};
use gpui::App;
use serde_json::Value;

const MAX_BYTES: usize = 64 * 1024;
const MAX_LINES: usize = 800;

// Tool updates and file reads both supply snapshots. Appending a whole update
// would duplicate earlier epochs every time an agent refreshed its output.
fn tail(text: &str, bytes: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(bytes))..]
}

pub(super) fn clean(text: &str) -> String {
    let mut output = String::new();
    let mut chars = tail(text, MAX_BYTES).chars().peekable();
    let mut line_start = 0;
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.next_if(|next| matches!(next, '[' | ']')) {
                Some('[') => {
                    chars.find(|c| ('@'..='~').contains(c));
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' => {
                output.push(ch);
                line_start = output.len();
            }
            '\r' if chars.peek().is_some_and(|next| *next != '\n') => output.truncate(line_start),
            '\t' => output.push(ch),
            _ if ch.is_control()
                || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => {}
            _ => output.push(ch),
        }
    }
    let output = output.trim_end();
    let start = output
        .rmatch_indices('\n')
        .nth(MAX_LINES - 1)
        .map_or(0, |(offset, _)| offset + 1);
    output[start..].to_owned()
}

fn raw_output(value: &Value) -> String {
    if let Some(text) = value
        .as_str()
        .or_else(|| value.get("aggregated_output")?.as_str())
        .or_else(|| value.get("output")?.as_str())
    {
        return clean(text);
    }
    let stream = |key| {
        tail(
            value.get(key).and_then(Value::as_str).unwrap_or_default(),
            MAX_BYTES,
        )
    };
    clean(&format!("{}\n{}", stream("stdout"), stream("stderr")))
}

pub(super) fn snapshot(call: &ToolCall, cx: &App) -> String {
    // A terminal may keep updating without another tool_call_update. Read only
    // the display buffer owned by this call, never its underlying descriptor.
    let mut remaining = MAX_BYTES;
    let mut parts = Vec::new();
    for piece in call.structured_content().iter().rev() {
        if remaining == 0 {
            break;
        }
        match piece {
            ToolCallContent::Terminal { terminal, .. } => {
                // current_output can be capped at the beginning of a long run.
                let output = terminal
                    .read(cx)
                    .inner()
                    .read(cx)
                    .last_n_non_empty_lines(MAX_LINES)
                    .join("\n");
                let part = tail(&output, remaining);
                remaining = remaining.saturating_sub(output.len());
                parts.push(part.to_owned());
            }
            // ACP v1 delivers plain text as ContentBlock, v2 as Text.
            ToolCallContent::Text { .. } | ToolCallContent::ContentBlock { .. } => {
                if let Some(text) = piece.text_content(cx).filter(|text| !text.is_empty()) {
                    parts.push(tail(text, remaining).to_owned());
                    remaining = remaining.saturating_sub(text.len());
                }
            }
            _ => {}
        }
    }
    parts.reverse();
    let text = clean(&parts.concat());
    if text.is_empty()
        && let Some(value) = &call.raw_output
    {
        return raw_output(value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_progress_replaces_only_the_current_line() {
        assert_eq!(
            clean("\x1b[32m开始\x1b[0m\r\n9%\r42%\r100%\nloss: 0.2\r"),
            "开始\n100%\nloss: 0.2"
        );
        assert_eq!(clean("\x1b]0;title\x07A\0B\x1b]foo\x1b\\C"), "ABC");
    }

    #[test]
    fn bounded_tail_preserves_utf8_and_latest_line() {
        let long = clean(&"损失值".repeat(MAX_BYTES));
        assert!(long.len() <= MAX_BYTES && long.ends_with("损失值"));
        let many = clean(&format!("first\n{}last", "epoch\n".repeat(900)));
        assert_eq!(many.lines().count(), MAX_LINES);
        assert!(!many.contains("first"));
        assert!(many.ends_with("last"));
    }

    #[test]
    fn only_output_fields_are_used() {
        assert_eq!(
            raw_output(
                &serde_json::json!({"stdout":"step 1","stderr":"warning","command":"hidden"})
            ),
            "step 1\nwarning"
        );
        assert!(raw_output(&serde_json::json!({"token":"hidden"})).is_empty());
    }
}
