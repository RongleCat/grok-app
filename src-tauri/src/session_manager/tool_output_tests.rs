use super::{extract_tool_output, push_output_chunk, TOOL_OUTPUT_MAX};
use serde_json::json;

#[test]
fn mixed_chunks_preserve_spacing_and_confirmed_diff_headers() {
    let mut raw = json!({
        "status": "completed",
        "content": [
            "  start ", " \t", null,
            {"type":"content","content":{"type":"text","text":"第二行"}},
            {"text":"inline"},
            {"type":"diff","path":"src/文件.rs"},
            {"type":"diff","path":""},
            "  end  \n"
        ]
    });
    assert_eq!(
        extract_tool_output(&raw).as_deref(),
        Some("  start \n第二行\ninline\n--- src/文件.rs\n  end")
    );
    raw["status"] = json!("failed");
    assert_eq!(
        extract_tool_output(&raw).as_deref(),
        Some("  start \n第二行\ninline\n  end")
    );
}

#[test]
fn cutoff_counts_separators_and_unicode_scalars_in_all_wire_shapes() {
    let first = "a".repeat(TOOL_OUTPUT_MAX - 3);
    let large = "结🦀尾".repeat(100_000);
    for item in [
        json!(large),
        json!({"text":large}),
        json!({"content":{"type":"text","text":large}}),
    ] {
        let raw = json!({"content":[first, item, "ignored"]});
        assert_eq!(extract_tool_output(&raw).unwrap(), format!("{first}\n结🦀"));
    }

    let first = "文".repeat(TOOL_OUTPUT_MAX - 7);
    let raw = json!({"status":"complete","content":[first, {"type":"diff","path":large}]});
    assert_eq!(
        extract_tool_output(&raw).unwrap(),
        format!("{first}\n--- 结🦀")
    );
}

#[test]
fn whitespace_is_trimmed_before_the_cutoff() {
    let first = "x".repeat(TOOL_OUTPUT_MAX - 1);
    for (text, expected) in [
        (format!("{first}  \t"), first.clone()),
        (format!("{first}  结束"), format!("{first} ")),
    ] {
        let raw = json!({"content":[{"text":text}]});
        assert_eq!(extract_tool_output(&raw).unwrap(), expected);
    }
    let raw = json!({"content":[first, "next"]});
    assert_eq!(extract_tool_output(&raw).unwrap(), format!("{first}\n"));
}

#[test]
fn large_chunks_never_enter_the_buffer_past_the_display_limit() {
    let mut output = String::new();
    let mut remaining = TOOL_OUTPUT_MAX;
    let large = "界".repeat(65_536);
    for _ in 0..64 {
        assert!(push_output_chunk(&mut output, &mut remaining, "", &large));
        assert_eq!(remaining, 0);
        assert_eq!(output.len(), TOOL_OUTPUT_MAX * '界'.len_utf8());
    }
}
