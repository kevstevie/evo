use serde_json::Value;
use std::io::{BufRead, Write};

/// What we observed across the stream. `final_text` is the assistant's
/// last message (`result` event), used as the stage's stdout payload for
/// downstream code that previously consumed claude's `--output-format json`.
#[derive(Debug, Default)]
pub struct StreamSummary {
    pub final_text: String,
    pub events_seen: u32,
    pub is_error: bool,
}

/// Read claude `--output-format stream-json` line-by-line, render each
/// event in the same visual style as Claude Code's interactive output,
/// and return a summary. Each line is one JSON object; non-JSON lines
/// are passed through with a marker.
pub fn pump<R: BufRead, W: Write>(
    reader: R,
    out: &mut W,
    stage_id: &str,
) -> std::io::Result<StreamSummary> {
    let mut summary = StreamSummary::default();
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        summary.events_seen += 1;
        match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => render_event(&v, out, stage_id, &mut summary)?,
            Err(_) => writeln!(out, "  (raw) {trimmed}")?,
        }
        out.flush()?;
    }
    Ok(summary)
}

fn render_event<W: Write>(
    v: &Value,
    out: &mut W,
    stage: &str,
    sum: &mut StreamSummary,
) -> std::io::Result<()> {
    let Some(kind) = v.get("type").and_then(|t| t.as_str()) else {
        return Ok(());
    };
    match kind {
        "system" => render_system(v, out, stage),
        "assistant" => render_assistant(v, out),
        "user" => render_user(v, out),
        "result" => render_result(v, out, sum),
        _ => Ok(()),
    }
}

fn render_system<W: Write>(v: &Value, out: &mut W, stage: &str) -> std::io::Result<()> {
    if v.get("subtype").and_then(|s| s.as_str()) != Some("init") {
        return Ok(());
    }
    let model = v.get("model").and_then(|m| m.as_str()).unwrap_or("?");
    writeln!(out)?;
    writeln!(out, "─── {stage} ({model}) ───")?;
    writeln!(out)
}

fn render_assistant<W: Write>(v: &Value, out: &mut W) -> std::io::Result<()> {
    let Some(content) = v.pointer("/message/content").and_then(|c| c.as_array()) else {
        return Ok(());
    };
    for block in content {
        let bt = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match bt {
            "text" => render_text_block(block, out)?,
            "thinking" => render_thinking_block(block, out)?,
            "tool_use" => render_tool_use_block(block, out)?,
            _ => {}
        }
    }
    Ok(())
}

fn render_text_block<W: Write>(block: &Value, out: &mut W) -> std::io::Result<()> {
    let Some(text) = block.get("text").and_then(|t| t.as_str()) else {
        return Ok(());
    };
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut lines = trimmed.lines();
    if let Some(first) = lines.next() {
        writeln!(out, "⏺ {first}")?;
    }
    for line in lines {
        writeln!(out, "  {line}")?;
    }
    Ok(())
}

fn render_thinking_block<W: Write>(block: &Value, out: &mut W) -> std::io::Result<()> {
    let Some(text) = block.get("thinking").and_then(|t| t.as_str()) else {
        return Ok(());
    };
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return Ok(());
    }
    writeln!(out, "✻ Thinking…")?;
    for line in trimmed.lines().take(3) {
        writeln!(out, "  {}", truncate_oneline(line, 200))?;
    }
    let extra = trimmed.lines().count().saturating_sub(3);
    if extra > 0 {
        writeln!(out, "  … ({extra} more lines)")?;
    }
    Ok(())
}

fn render_tool_use_block<W: Write>(block: &Value, out: &mut W) -> std::io::Result<()> {
    let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("?");
    let input_summary = block
        .get("input")
        .map(summarize_input)
        .unwrap_or_default();
    writeln!(out, "⏺ {name}({input_summary})")
}

fn render_user<W: Write>(v: &Value, out: &mut W) -> std::io::Result<()> {
    let Some(content) = v.pointer("/message/content").and_then(|c| c.as_array()) else {
        return Ok(());
    };
    for block in content {
        if block.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
            continue;
        }
        let is_error = block.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false);
        let preview = extract_tool_result_text(block).unwrap_or_default();
        write_tool_result(out, &preview, is_error)?;
    }
    Ok(())
}

fn write_tool_result<W: Write>(out: &mut W, text: &str, is_error: bool) -> std::io::Result<()> {
    let trimmed = text.trim_matches('\n');
    if trimmed.is_empty() {
        writeln!(out, "  ⎿  (no output)")?;
        return Ok(());
    }
    let max_lines = 4;
    let all_lines: Vec<&str> = trimmed.lines().collect();
    let total = all_lines.len();
    let shown = all_lines.iter().take(max_lines).copied().collect::<Vec<_>>();

    let mut iter = shown.into_iter();
    if let Some(first) = iter.next() {
        let head = if is_error { "  ⎿  ✗ " } else { "  ⎿  " };
        writeln!(out, "{head}{}", truncate_oneline(first, 200))?;
    }
    for line in iter {
        writeln!(out, "     {}", truncate_oneline(line, 200))?;
    }
    if total > max_lines {
        writeln!(out, "     … ({} more lines)", total - max_lines)?;
    }
    Ok(())
}

fn render_result<W: Write>(
    v: &Value,
    out: &mut W,
    sum: &mut StreamSummary,
) -> std::io::Result<()> {
    if let Some(text) = v.get("result").and_then(|r| r.as_str()) {
        sum.final_text = text.to_string();
    }
    sum.is_error = v.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false);
    let cost = v.get("total_cost_usd").and_then(|c| c.as_f64()).unwrap_or(0.0);
    let dur_ms = v.get("duration_ms").and_then(|d| d.as_u64()).unwrap_or(0);
    let turns = v.get("num_turns").and_then(|t| t.as_u64()).unwrap_or(0);
    let mark = if sum.is_error { "✗" } else { "✓" };
    let status = if sum.is_error { "error" } else { "ok" };
    writeln!(out)?;
    writeln!(
        out,
        "{mark} {status} · {turns} turn(s) · {:.1}s · ${:.4}",
        dur_ms as f64 / 1000.0,
        cost
    )
}

fn summarize_input(v: &Value) -> String {
    if let Some(obj) = v.as_object() {
        for key in ["file_path", "command", "path", "pattern", "url", "description"] {
            if let Some(val) = obj.get(key).and_then(|x| x.as_str()) {
                return truncate_oneline(val, 80);
            }
        }
    }
    truncate_oneline(&v.to_string(), 80)
}

fn extract_tool_result_text(block: &Value) -> Option<String> {
    let content = block.get("content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = content.as_array() {
        for entry in arr {
            if let Some(text) = entry.get("text").and_then(|t| t.as_str()) {
                return Some(text.to_string());
            }
        }
    }
    None
}

/// Collapse newlines into spaces and cap at `max_chars`. Used for
/// single-line previews where preserving the structure isn't worth it.
fn truncate_oneline(s: &str, max_chars: usize) -> String {
    let one_line: String = s.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
    if one_line.chars().count() <= max_chars {
        return one_line;
    }
    let prefix: String = one_line.chars().take(max_chars).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn pumps_text_tool_use_and_result() {
        let input = r#"{"type":"system","subtype":"init","model":"opus"}
{"type":"assistant","message":{"content":[{"type":"text","text":"hi there"}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/x.rs"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","content":"line1\nline2","is_error":false}]}}
{"type":"result","subtype":"success","is_error":false,"duration_ms":1234,"total_cost_usd":0.012,"num_turns":2,"result":"final answer"}
"#;
        let mut out = Vec::new();
        let sum = pump(Cursor::new(input), &mut out, "spec").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("─── spec (opus) ───"));
        assert!(text.contains("⏺ hi there"));
        assert!(text.contains("⏺ Read(/x.rs)"));
        assert!(text.contains("  ⎿  line1"));
        assert!(text.contains("     line2"));
        assert!(text.contains("✓ ok · 2 turn(s)"));
        assert_eq!(sum.final_text, "final answer");
        assert!(!sum.is_error);
        assert_eq!(sum.events_seen, 5);
    }

    #[test]
    fn flags_error_result() {
        let input = r#"{"type":"result","subtype":"error","is_error":true,"duration_ms":50,"total_cost_usd":0.0,"num_turns":1}
"#;
        let mut out = Vec::new();
        let sum = pump(Cursor::new(input), &mut out, "verify").unwrap();
        assert!(sum.is_error);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("✗ error · 1 turn(s)"));
    }

    #[test]
    fn errored_tool_result_uses_x_marker() {
        let input = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"boom","is_error":true}]}}
"#;
        let mut out = Vec::new();
        pump(Cursor::new(input), &mut out, "impl").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("  ⎿  ✗ boom"));
    }

    #[test]
    fn assistant_text_continuation_is_indented() {
        let input = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"first line\nsecond line\nthird line"}]}}
"#;
        let mut out = Vec::new();
        pump(Cursor::new(input), &mut out, "spec").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("⏺ first line"));
        assert!(text.contains("  second line"));
        assert!(text.contains("  third line"));
    }

    #[test]
    fn long_tool_result_is_truncated_with_summary() {
        let input = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"a\nb\nc\nd\ne\nf","is_error":false}]}}
"#;
        let mut out = Vec::new();
        pump(Cursor::new(input), &mut out, "impl").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("  ⎿  a"));
        assert!(text.contains("     d"));
        assert!(text.contains("… (2 more lines)"));
        assert!(!text.contains("     e"));
    }

    #[test]
    fn truncate_caps_long_strings_and_collapses_newlines() {
        let s = format!("a\nb{}", "x".repeat(200));
        let got = truncate_oneline(&s, 10);
        assert!(got.ends_with('…'));
        assert!(!got.contains('\n'));
        assert_eq!(got.chars().count(), 11);
    }

    #[test]
    fn non_json_lines_are_passed_through() {
        let mut out = Vec::new();
        pump(Cursor::new("not json here\n"), &mut out, "plan").unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("(raw) not json here"));
    }
}
