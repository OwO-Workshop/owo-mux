use owo_mux_core::{
    claude_transcript_markdown_for_selection, has_markdown_structure, render_to_markdown,
    selection_to_markdown,
};

// Real Claude Code 2.1.337 renders (`tmux capture-pane -p` at 100 and 64 columns) and the matching transcript
// lines, scrubbed down to the assistant text blocks.
const WIDE: &str = include_str!("fixtures/claude_code/render_markdown_wide.txt");
const NARROW: &str = include_str!("fixtures/claude_code/render_markdown_narrow.txt");
const TRANSCRIPT: &str = include_str!("fixtures/claude_code/transcript_markdown.jsonl");

const WIDE_MARKDOWN: &str = "## Fruit

| Name | Color | Notes |
| --- | --- | --- |
| Apple | Red | Crisp and sweet, widely available year round, good for lunch boxes. |
| Banana | Yellow | Soft and sweet, rich in potassium, easy to eat on the go. |
| Blueberry | Blue | Small and tart-sweet, packed with antioxidants, great in breakfast bowls. |

- Eating fruit
  - Fresh
  - Dried
- Cooking with fruit

```
fn main() {
    let fruits = vec![\"apple\", \"banana\"];
    for f in &fruits {
        println!(\"{}\", f);
    }
}
```";

const NARROW_MARKDOWN: &str = "## Steps

1. Open a terminal and create a new file named hello.py.
2. Add the two lines of code shown below to the file.
3. Run the file with python hello.py to see the output.

| Key | Meaning |
| --- | --- |
| Assignment statement: name = value here | Assigns a value to a named variable here |
| print() | Prints text to the standard output stream |

```
name = \"world\"
print(f\"Hello, {name}\")
```";

/// Lines of `render` from the first line containing `from` through the first later line containing `to`.
fn slice_lines(render: &str, from: &str, to: &str) -> String {
    let lines: Vec<&str> = render.lines().collect();
    let start = lines.iter().position(|line| line.contains(from));
    let end = start.and_then(|s| {
        lines[s..]
            .iter()
            .position(|line| line.contains(to))
            .map(|e| s + e)
    });
    match (start, end) {
        (Some(s), Some(e)) => lines[s..=e].join("\n"),
        _ => String::new(),
    }
}

#[test]
fn converts_real_wide_render_with_wrapped_cell_nested_list_and_code() {
    assert_eq!(render_to_markdown(WIDE), WIDE_MARKDOWN);
}

#[test]
fn converts_real_narrow_render_with_cells_wrapped_in_every_column() {
    assert_eq!(render_to_markdown(NARROW), NARROW_MARKDOWN);
}

#[test]
fn converts_table_with_only_a_header_separator_one_row_per_line() {
    let render =
        "┌─────┬─────┐\n│ a   │ b   │\n├─────┼─────┤\n│ 1   │ 2   │\n│ 3   │ x|y │\n└─────┴─────┘";
    assert_eq!(
        render_to_markdown(render),
        "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | x\\|y |"
    );
}

#[test]
fn folds_a_lone_wrapped_body_row_under_claude_row_rules() {
    let render = "┌──────┬───────────┐\n│ Key  │ Meaning   │\n├──────┼───────────┤\n│ a    │ first     │\n│      │ second    │\n└──────┴───────────┘";
    assert_eq!(
        render_to_markdown(render),
        "| Key | Meaning |\n| --- | --- |\n| a | first second |"
    );
}

#[test]
fn converts_glyph_bullets_keeping_nesting_and_trims_padding() {
    let render = "• Fruit   \n  ◦ Apple\n  ◦ Pear  \n• Veg";
    assert_eq!(
        render_to_markdown(render),
        "- Fruit\n  - Apple\n  - Pear\n- Veg"
    );
}

#[test]
fn fences_indented_code_blocks_and_keeps_prose() {
    let render = "Run this:\n\n    cargo test\n      --workspace\n\nThen ship it.";
    assert_eq!(
        render_to_markdown(render),
        "Run this:\n\n```\ncargo test\n  --workspace\n```\n\nThen ship it."
    );
}

#[test]
fn turns_lone_title_line_into_heading_only_when_more_follows() {
    assert_eq!(
        render_to_markdown("Summary\n\nIt works."),
        "## Summary\n\nIt works."
    );
    assert_eq!(render_to_markdown("Summary"), "Summary");
}

#[test]
fn leaves_existing_fences_untouched() {
    let render = "```rust\nlet x = 1;\n\nlet y = 2;\n```";
    assert_eq!(render_to_markdown(render), render);
}

#[test]
fn detects_markdown_structure_only_where_present() {
    assert!(has_markdown_structure(WIDE));
    assert!(has_markdown_structure(NARROW));
    assert!(has_markdown_structure("• one\n• two"));
    assert!(!has_markdown_structure("just some plain output text."));
    assert!(!has_markdown_structure("$ ls\nCargo.toml  crates"));
    assert!(!has_markdown_structure("Done\n\nAll tests passed."));
}

#[test]
fn transcript_lookup_maps_a_wrapped_table_selection_to_its_source_table() {
    let selection = slice_lines(NARROW, "┌", "┘");
    assert_eq!(
        claude_transcript_markdown_for_selection(TRANSCRIPT, &selection).as_deref(),
        Some(
            "| Key | Meaning |\n|---|---|\n| Assignment statement: name = value here | Assigns a value to a named variable here |\n| print() | Prints text to the standard output stream |"
        )
    );
}

#[test]
fn transcript_lookup_expands_a_partial_selection_to_whole_blocks() {
    let selection = slice_lines(WIDE, "Blueberry", "Fresh");
    assert_eq!(
        claude_transcript_markdown_for_selection(TRANSCRIPT, &selection).as_deref(),
        Some(
            "| Name | Color | Notes |\n|---|---|---|\n| Apple | Red | Crisp and sweet, widely available year round, good for lunch boxes. |\n| Banana | Yellow | Soft and sweet, rich in potassium, easy to eat on the go. |\n| Blueberry | Blue | Small and tart-sweet, packed with antioxidants, great in breakfast bowls. |\n\n- Eating fruit\n  - Fresh\n  - Dried\n- Cooking with fruit"
        )
    );
}

#[test]
fn transcript_lookup_returns_the_fenced_source_for_a_line_inside_code() {
    let selection = slice_lines(WIDE, "let fruits", "let fruits");
    assert_eq!(
        claude_transcript_markdown_for_selection(TRANSCRIPT, &selection).as_deref(),
        Some(
            "```rust\nfn main() {\n    let fruits = vec![\"apple\", \"banana\"];\n    for f in &fruits {\n        println!(\"{}\", f);\n    }\n}\n```"
        )
    );
}

#[test]
fn transcript_lookup_returns_the_whole_message_for_the_whole_render() {
    let selection = NARROW;
    assert_eq!(
        claude_transcript_markdown_for_selection(TRANSCRIPT, selection).as_deref(),
        Some(
            "### Steps\n\n1. Open a terminal and create a new file named `hello.py`.\n2. Add the two lines of code shown below to the file.\n3. Run the file with `python hello.py` to see the output.\n\n| Key | Meaning |\n|---|---|\n| Assignment statement: name = value here | Assigns a value to a named variable here |\n| print() | Prints text to the standard output stream |\n\n```python\nname = \"world\"\nprint(f\"Hello, {name}\")\n```"
        )
    );
}

#[test]
fn transcript_lookup_misses_text_the_transcript_never_held() {
    assert_eq!(
        claude_transcript_markdown_for_selection(TRANSCRIPT, "cargo build --release finished"),
        None
    );
    assert_eq!(
        claude_transcript_markdown_for_selection("not json\n{\"type\":", "Eating fruit"),
        None
    );
}

#[test]
fn selection_prefers_transcript_source_and_falls_back_to_the_converter() {
    let selection = slice_lines(NARROW, "┌", "┘");
    let from_transcript = selection_to_markdown(&selection, Some(TRANSCRIPT));
    assert!(from_transcript.starts_with("| Key | Meaning |\n|---|---|"));
    let converted = render_to_markdown(&selection);
    assert_eq!(selection_to_markdown(&selection, None), converted);
    assert_eq!(selection_to_markdown(&selection, Some("")), converted);
}
