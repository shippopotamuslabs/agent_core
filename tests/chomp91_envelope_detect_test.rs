//! CHOMP-91: one-crossing envelope format detection.
//!
//! Detection reports the earliest canonical strong marker. It does not
//! parse, and it does not fall through when the committed shape's tool
//! name is unknown. Parsing that shape is the existing declared-format
//! parser.

#[path = "support/mod.rs"]
mod support;

use agent_core::tool_call_format::ToolCallFormat;
use agent_core::tool_parse::detect_envelope_format;
use agent_core::tool_parse::result::ToolParseFailureReason;
use support::enclave_test_semantics::parse_enclave_tool_calls;

fn assert_detected(raw: &str, format: ToolCallFormat) {
    assert_eq!(
        detect_envelope_format(raw),
        Some(format),
        "detected shape for {raw:?}"
    );
    assert_ne!(format, ToolCallFormat::Structured);
}

fn assert_parses(raw: &str, format: ToolCallFormat, tool: &str) {
    assert_detected(raw, format);
    let batch = parse_enclave_tool_calls(raw, format);
    assert!(
        batch.failures.is_empty(),
        "parse of detected {format:?} failed: {batch:?}"
    );
    assert_eq!(batch.successes.len(), 1, "{batch:?}");
    assert_eq!(batch.successes[0].tool_name, tool);
}

#[test]
fn detects_xml_tool_call_including_case_and_space() {
    assert_parses(
        r#"<tool_call>{"name":"web_search","arguments":{"query":"q"}}</tool_call>"#,
        ToolCallFormat::XmlToolCall,
        "web_search",
    );
    assert_parses(
        r#"<TOOL_CALL>{"name":"web_search","arguments":{"query":"q"}}</TOOL_CALL>"#,
        ToolCallFormat::XmlToolCall,
        "web_search",
    );
    assert_parses(
        r#"< tool_call >{"name":"web_search","arguments":{"query":"q"}}</tool_call>"#,
        ToolCallFormat::XmlToolCall,
        "web_search",
    );
}

#[test]
fn detects_dsml_including_fullwidth_and_spaced() {
    assert_parses(
        "<|DSML|tool_calls><|DSML|invoke name=\"web_search\">\
         <|DSML|parameter name=\"query\" string=\"true\">q</|DSML|parameter>\
         </|DSML|invoke></|DSML|tool_calls>",
        ToolCallFormat::Dsml,
        "web_search",
    );
    assert_parses(
        "<｜｜DSML｜｜tool_calls><｜｜DSML｜｜invoke name=\"web_search\">\
         <｜｜DSML｜｜parameter name=\"query\" string=\"true\">q</｜｜DSML｜｜parameter>\
         </｜｜DSML｜｜invoke></｜｜DSML｜｜tool_calls>",
        ToolCallFormat::Dsml,
        "web_search",
    );
    assert_parses(
        "< | DSML | tool_calls>< | DSML | invoke name=\"web_search\">\
         < | DSML | parameter name=\"query\" string=\"true\">q</ | DSML | parameter>\
         </ | DSML | invoke></ | DSML | tool_calls>",
        ToolCallFormat::Dsml,
        "web_search",
    );
}

#[test]
fn detects_bracket_array_case_insensitively() {
    assert_parses(
        r#"[TOOL_CALLS] [{"name":"web_search","arguments":{"query":"q"}}]"#,
        ToolCallFormat::BracketArray,
        "web_search",
    );
    assert_parses(
        "I will search now.\n[tool_calls] [{\"name\": \"web_search\", \"arguments\": {\"query\": \"q\"}}]",
        ToolCallFormat::BracketArray,
        "web_search",
    );
}

#[test]
fn detects_cdata_call_brace_and_leading_raw_json() {
    assert_parses(
        r#"<![CDATA[<tool>{"name":"web_search","arguments":{"query":"q"}}</tool>]]>"#,
        ToolCallFormat::Cdata,
        "web_search",
    );
    assert_parses(
        r#"<![cdata[<tool>{"name":"web_search","arguments":{"query":"q"}}</tool>]]>"#,
        ToolCallFormat::Cdata,
        "web_search",
    );
    assert_parses(
        r#"call:web_search{query="q"}"#,
        ToolCallFormat::CallBrace,
        "web_search",
    );
    assert_parses(
        r#"call : web_search {query="q"}"#,
        ToolCallFormat::CallBrace,
        "web_search",
    );
    assert_parses(
        " \n{ \"name\" : \"web_search\", \"arguments\": {\"query\": \"q\"} }",
        ToolCallFormat::RawJson,
        "web_search",
    );
}

#[test]
fn plain_text_and_prose_json_are_not_a_format() {
    assert_eq!(detect_envelope_format(""), None);
    assert_eq!(detect_envelope_format("hello from the model"), None);
    assert_eq!(detect_envelope_format("call: the API, do this next."), None);
    let prose = "I will fetch that.\n\
                 {\"name\":\"web_extract\",\"arguments\":{\"urls\":[\"https://example.com\"]}}\n\
                 Done.";
    assert_eq!(detect_envelope_format(prose), None);
    let declared = parse_enclave_tool_calls(prose, ToolCallFormat::RawJson);
    assert_eq!(declared.successes.len(), 1);
    assert_eq!(declared.successes[0].tool_name, "web_extract");
}

#[test]
fn earliest_marker_wins_when_two_shapes_are_present() {
    let raw = "call:web_search{query=\"q\"}\n\
               <tool_call>{\"name\":\"web_search\",\"arguments\":{\"query\":\"later\"}}</tool_call>";
    assert_detected(raw, ToolCallFormat::CallBrace);
    let raw = "<tool_call>{\"name\":\"web_search\",\"arguments\":{\"query\":\"q\"}}</tool_call>\n\
               [TOOL_CALLS] [{\"name\":\"web_search\",\"arguments\":{\"query\":\"later\"}}]";
    assert_detected(raw, ToolCallFormat::XmlToolCall);
}

#[test]
fn unknown_tool_dsml_fails_in_dsml_not_as_embedded_raw_json() {
    // The parameter body is a catalog tool's raw JSON. A probe that treated
    // UnknownTool as "try the next shape" would parse that object as
    // web_search and run the wrong tool. Detection commits to DSML.
    let raw = "<|DSML|tool_calls><|DSML|invoke name=\"unknown_tool\">\
               <|DSML|parameter name=\"blob\" string=\"false\">\
               {\"name\":\"web_search\",\"arguments\":{\"query\":\"q\"}}\
               </|DSML|parameter></|DSML|invoke></|DSML|tool_calls>";
    assert_detected(raw, ToolCallFormat::Dsml);
    let batch = parse_enclave_tool_calls(raw, ToolCallFormat::Dsml);
    assert!(batch.successes.is_empty(), "{batch:?}");
    assert_eq!(batch.failures.len(), 1, "{batch:?}");
    assert_eq!(
        batch.failures[0].reason,
        ToolParseFailureReason::UnknownTool {
            name: "unknown_tool".into(),
        }
    );
    assert_eq!(batch.failures[0].format_hint.as_deref(), Some("dsml"));
    let as_raw = parse_enclave_tool_calls(raw, ToolCallFormat::RawJson);
    assert!(
        as_raw
            .successes
            .iter()
            .any(|field| field.tool_name == "web_search"),
        "control: raw-json parse of the embedded object is a different shape: {as_raw:?}"
    );
}

#[test]
fn unknown_tool_xml_fails_in_xml_not_as_raw_json() {
    let raw = r#"<tool_call>{"name":"unknown_tool","arguments":{"query":"q"}}</tool_call>"#;
    assert_detected(raw, ToolCallFormat::XmlToolCall);
    let batch = parse_enclave_tool_calls(raw, ToolCallFormat::XmlToolCall);
    assert_eq!(batch.failures.len(), 1, "{batch:?}");
    assert_eq!(
        batch.failures[0].reason,
        ToolParseFailureReason::UnknownTool {
            name: "unknown_tool".into(),
        }
    );
    assert_eq!(
        batch.failures[0].format_hint.as_deref(),
        Some("xml-tool-call")
    );
    let as_raw = parse_enclave_tool_calls(raw, ToolCallFormat::RawJson);
    assert_eq!(as_raw.failures.len(), 1, "{as_raw:?}");
    assert_eq!(
        as_raw.failures[0].reason,
        ToolParseFailureReason::UnknownTool {
            name: "unknown_tool".into(),
        }
    );
    assert_eq!(as_raw.failures[0].format_hint.as_deref(), Some("raw-json"));
}

#[cfg(feature = "ffi")]
#[test]
fn ffi_detect_tool_call_format_matches_the_native_query() {
    let raw = r#"<tool_call>{"name":"web_search","arguments":{"query":"q"}}</tool_call>"#;
    assert_eq!(
        agent_core::detect_tool_call_format(raw),
        Some(agent_core::FfiToolCallFormat::XmlToolCall)
    );
    assert_eq!(
        agent_core::detect_tool_call_format("hello from the model"),
        None
    );
    let dsml = "<|DSML|tool_calls><|DSML|invoke name=\"unknown_tool\">\
                <|DSML|parameter name=\"x\" string=\"true\">y</|DSML|parameter>\
                </|DSML|invoke></|DSML|tool_calls>";
    assert_eq!(
        agent_core::detect_tool_call_format(dsml),
        Some(agent_core::FfiToolCallFormat::Dsml)
    );
}
