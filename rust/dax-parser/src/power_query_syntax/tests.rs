use super::{PROTOCOL, REQUEST_BYTES, run};
use serde_json::{Value, json};

fn respond(bytes: &[u8]) -> Value {
    serde_json::from_slice(&run(bytes)).unwrap()
}

fn request(source: &str) -> Value {
    let request = json!({"protocol": PROTOCOL, "source": source});
    respond(&serde_json::to_vec(&request).unwrap())
}

fn nodes(source: &str) -> Value {
    let response = request(source);
    assert_eq!(response["status"], "ok", "{source}: {response}");
    response["nodes"].clone()
}

fn reason(source: &str) -> String {
    let response = request(source);
    assert_eq!(response["status"], "rejected", "{source}");
    response["reason"].as_str().unwrap().to_owned()
}

#[test]
fn nodes_are_emitted_children_first() {
    assert_eq!(
        nodes(
            r##"let Source = #table({"A"}, {{1}}), #"Final Step" = Source{0}[A] in #"Final Step""##
        ),
        json!([
            ["name", "#table", 0],
            ["text", "A", 0],
            ["list", "", 1],
            ["number", "1", 0],
            ["list", "", 1],
            ["list", "", 1],
            ["call", "", 3],
            ["binding", "Source", 1],
            ["name", "Source", 0],
            ["number", "0", 0],
            ["select", "", 2],
            ["field", "A", 1],
            ["binding", "Final Step", 1],
            ["name", "Final Step", 0],
            ["let", "", 3]
        ])
    );
}

#[test]
fn operators_bind_by_precedence_and_associate_left() {
    assert_eq!(
        nodes("not a = b or c & d & e <> f"),
        json!([
            ["name", "a", 0],
            ["not", "", 1],
            ["name", "b", 0],
            ["operation", "=", 2],
            ["name", "c", 0],
            ["name", "d", 0],
            ["operation", "&", 2],
            ["name", "e", 0],
            ["operation", "&", 2],
            ["name", "f", 0],
            ["operation", "<>", 2],
            ["operation", "or", 2]
        ])
    );
}

#[test]
fn brackets_distinguish_fields_from_records() {
    assert_eq!(nodes("[]"), json!([["record", "", 0]]));
    assert_eq!(
        nodes("[Order /* gap */ Date]"),
        json!([["field", "Order Date", 0]])
    );
    assert_eq!(
        nodes("[Unit Price = -1.50, Kind = type text]"),
        json!([
            ["number", "-1.50", 0],
            ["binding", "Unit Price", 1],
            ["type", "text", 0],
            ["binding", "Kind", 1],
            ["record", "", 2]
        ])
    );
    assert_eq!(reason("[][a]"), "m_unsupported");
}

#[test]
fn text_escapes_decode_once() {
    assert_eq!(
        nodes(r##""a""b#(cr,lf)#(tab)#(#)(0041)#(0042)#(0001F600)#(open""##),
        json!([["text", "a\"b\r\n\t#(0041)B\u{1f600}#(open", 0]])
    );
    assert_eq!(
        nodes("\"#(\u{0660}\u{0660}\u{0664}\u{0661})\""),
        json!([["text", "A", 0]])
    );
    for source in ["\"#(D800)\"", "\"#(00110000)\""] {
        assert_eq!(reason(source), "m_invalid", "{source}");
    }
    for source in ["\"#()\"", "\"#(nope)\"", "\"#(041)\"", "\"#(cr, lf)\""] {
        assert_eq!(reason(source), "m_unsupported", "{source}");
    }
}

#[test]
fn malformed_sources_keep_their_error_codes() {
    for source in [
        "",
        " // only a comment",
        "f(",
        "let a = ",
        "let a = 1, a = 2 in a",
        "[a = 1, a = 2]",
    ] {
        assert_eq!(reason(source), "m_invalid", "{source}");
    }
    for source in [
        "a b",
        "1 +",
        "{1,}",
        "[a",
        "/* open",
        "\"open",
        "#tables",
        "let \"a\" = 1 in a",
        "a..b",
        ")",
    ] {
        assert_eq!(reason(source), "m_unsupported", "{source}");
    }
}

#[test]
fn unicode_names_and_spaces_match_the_previous_lexer() {
    assert_eq!(
        nodes("a\u{f1}o\u{1c}&\u{3000}x\u{b2}"),
        json!([
            ["name", "a\u{f1}o", 0],
            ["name", "x\u{b2}", 0],
            ["operation", "&", 2]
        ])
    );
    for source in ["\u{f1}", "a\u{301}"] {
        assert_eq!(reason(source), "m_unsupported", "{source}");
    }
}

#[test]
fn budgets_bound_source_tokens_and_nesting() {
    let source = format!("\"{}\"", "a".repeat(128 * 1024 - 2));
    assert_eq!(nodes(&source).as_array().unwrap().len(), 1);
    assert_eq!(reason(&format!("{source} ")), "m_budget");

    let chain = format!("a{}", "&a".repeat(5_999));
    assert_eq!(nodes(&chain).as_array().unwrap().len(), 11_999);
    assert_eq!(reason(&format!("{chain}&a")), "m_budget");

    let nested = |depth: usize| format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
    assert_eq!(nodes(&nested(499)), json!([["number", "1", 0]]));
    assert_eq!(reason(&nested(500)), "m_budget");
    assert_eq!(reason(&nested(5_000)), "m_budget");
}

#[test]
fn invalid_requests_are_rejected_before_parsing() {
    let source = json!("1");
    for request in [
        json!({"protocol": "other", "source": source}),
        json!({"protocol": PROTOCOL}),
        json!({"protocol": PROTOCOL, "source": 1}),
        json!({"protocol": PROTOCOL, "source": source, "extra": true}),
    ] {
        let response = respond(&serde_json::to_vec(&request).unwrap());
        assert_eq!(response["reason"], "invalid_request", "{request}");
    }
    let response = respond(&vec![b' '; REQUEST_BYTES + 1]);
    assert_eq!(response["reason"], "request_budget");
}
