// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public `WSAUDIT` / `WSAUDITMODE` compatibility tests.

use std::error::Error;
use std::io;

use warpscript::{Stack, Value};

fn json_output(stack: &mut Stack) -> Result<String, Box<dyn Error>> {
    let json_value = stack.pop()?;
    let Value::String(json) = json_value else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WSAUDIT JSON output should be a STRING",
        )
        .into());
    };
    Ok(json.to_string())
}

fn macro_snapshot(stack: &mut Stack) -> Result<String, Box<dyn Error>> {
    let macro_value = stack.pop()?;
    let Value::Macro(macro_value) = macro_value else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WSAUDITMODE should leave its audited macro on the stack",
        )
        .into());
    };
    Ok(macro_value.snapshot(true))
}

#[test]
fn audit_mode_keeps_top_level_execution_normal() -> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.exec_checked("WSAUDITMODE 1 2 + WSAUDIT ->JSON")?;

    assert_eq!(json_output(&mut stack)?, "[]");
    assert_eq!(stack.pop()?, Value::Long(3));
    Ok(())
}

#[test]
fn audit_records_keep_warp_10_line_and_utf16_positions() -> Result<(), Box<dyn Error>> {
    let mut lines_stack = Stack::new();
    lines_stack.exec_checked("WSAUDITMODE <%\n 1\n UNKNOWN\n%> WSAUDIT ->JSON")?;
    assert_eq!(
        json_output(&mut lines_stack)?,
        r#"[{"type":"UNKNOWN","line":3,"position":1,"position.end":8,"statement":"UNKNOWN"}]"#
    );

    let mut unicode_stack = Stack::new();
    unicode_stack.exec_checked("WSAUDITMODE <% '😀' UNKNOWN %> WSAUDIT ->JSON")?;
    assert_eq!(
        json_output(&mut unicode_stack)?,
        r#"[{"type":"UNKNOWN","line":1,"position":20,"position.end":27,"statement":"UNKNOWN"}]"#
    );

    let mut direct_line_stack = Stack::new();
    direct_line_stack.exec_line("WSAUDITMODE <% UNKNOWN %> WSAUDIT ->JSON")?;
    assert_eq!(
        json_output(&mut direct_line_stack)?,
        r#"[{"type":"UNKNOWN","line":-1,"position":15,"position.end":22,"statement":"UNKNOWN"}]"#
    );
    Ok(())
}

#[test]
fn unknown_functions_are_reported_and_later_macro_statements_are_parsed()
-> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.exec_checked("WSAUDITMODE <% UNKNOWN 7 %> WSAUDIT ->JSON")?;

    assert_eq!(
        json_output(&mut stack)?,
        r#"[{"type":"UNKNOWN","line":1,"position":15,"position.end":22,"statement":"UNKNOWN"}]"#,
        "WSAUDIT should report the unknown statement at its source range"
    );
    assert_eq!(
        macro_snapshot(&mut stack)?,
        "<% 'Unknown%20function%20%28UNKNOWN%29%20%28line%201%2C%20position%2015%29.' MSGFAIL 7 %>",
        "an audited unknown statement should remain executable in the compiled macro"
    );
    Ok(())
}

#[test]
fn syntax_errors_are_reported_with_line_and_position() -> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.exec_checked("WSAUDITMODE <% \"unterminated\n%> WSAUDIT ->JSON")?;

    assert_eq!(
        json_output(&mut stack)?,
        r#"[{"type":"WS_EXCEPTION","line":1,"position":15,"position.end":27,"statement":"Cannot find end of string"}]"#,
        "WSAUDIT should retain parser exceptions and their source range"
    );
    assert_eq!(
        macro_snapshot(&mut stack)?,
        "<% 'Exception%20%28Cannot%20find%20end%20of%20string%29%20%28line%201%2C%20position%2015%29.' MSGFAIL %>",
        "an audited parser exception should remain executable in the compiled macro"
    );
    Ok(())
}

#[test]
fn statement_errors_are_audited_with_their_source_context() -> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.exec_checked("WSAUDITMODE <% S> %> WSAUDIT ->JSON")?;

    assert_eq!(
        json_output(&mut stack)?,
        r#"[{"type":"WS_EXCEPTION","line":1,"position":15,"position.end":17,"statement":"Not inside a secure script definition."}]"#
    );
    assert_eq!(
        macro_snapshot(&mut stack)?,
        "<% 'Exception%20%28Not%20inside%20a%20secure%20script%20definition.%29%20%28line%201%2C%20position%2015%29.' MSGFAIL %>"
    );
    Ok(())
}

#[test]
fn comment_and_url_decode_errors_are_audited() -> Result<(), Box<dyn Error>> {
    let mut comment_stack = Stack::new();
    comment_stack.exec_checked("WSAUDITMODE <% 1 */ 2 %> WSAUDIT ->JSON")?;
    assert_eq!(
        json_output(&mut comment_stack)?,
        r#"[{"type":"WS_EXCEPTION","line":1,"position":17,"position.end":18,"statement":"Not inside a comment."}]"#
    );
    assert_eq!(
        macro_snapshot(&mut comment_stack)?,
        "<% 1 'Exception%20%28Not%20inside%20a%20comment.%29%20%28line%201%2C%20position%2017%29.' MSGFAIL 2 %>"
    );

    let mut decode_stack = Stack::new();
    decode_stack.exec_checked("WSAUDITMODE <% '%' %> WSAUDIT ->JSON")?;
    assert_eq!(
        json_output(&mut decode_stack)?,
        r#"[{"type":"WS_EXCEPTION","line":1,"position":15,"position.end":18,"statement":"URLDecoder: Incomplete trailing escape (%) pattern"}]"#
    );
    Ok(())
}

#[test]
fn multiline_syntax_errors_are_audited_and_parsing_resumes_on_the_next_line()
-> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.exec_checked("WSAUDITMODE <% 1 <' ignored\n%> WSAUDIT ->JSON")?;
    assert_eq!(
        json_output(&mut stack)?,
        r#"[{"type":"WS_EXCEPTION","line":1,"position":17,"position.end":17,"statement":"Can only start multiline strings by using <' on a line by itself."}]"#
    );
    Ok(())
}

#[test]
fn ambiguous_string_separators_are_audit_warnings() -> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.exec_checked("WSAUDITMODE <% 'a'b' %> WSAUDIT ->JSON")?;

    assert_eq!(
        json_output(&mut stack)?,
        r#"[{"type":"WS_WARNING","line":1,"position":15,"position.end":20,"statement":"Separator found inside the string"}]"#,
        "WSAUDIT should include parser warnings with the quoted source range"
    );
    assert_eq!(macro_snapshot(&mut stack)?, "<% 'a%27b' %>");
    Ok(())
}

#[test]
fn warnings_are_collected_even_outside_macros_and_a_new_mode_resets_them()
-> Result<(), Box<dyn Error>> {
    let mut warning_stack = Stack::new();
    warning_stack.exec_checked("WSAUDITMODE 'a'b' WSAUDIT ->JSON")?;
    assert_eq!(
        json_output(&mut warning_stack)?,
        r#"[{"type":"WS_WARNING","line":1,"position":12,"position.end":17,"statement":"Separator found inside the string"}]"#
    );

    let mut reset_stack = Stack::new();
    reset_stack.exec_checked("WSAUDITMODE <% UNKNOWN %> WSAUDITMODE WSAUDIT ->JSON")?;
    assert_eq!(json_output(&mut reset_stack)?, "[]");
    Ok(())
}

#[test]
fn nested_macros_remain_in_audit_mode_until_the_outer_macro_closes() -> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.exec_checked("WSAUDITMODE <% <% UNKNOWN %> %> WSAUDIT ->JSON")?;
    assert_eq!(
        json_output(&mut stack)?,
        r#"[{"type":"UNKNOWN","line":1,"position":18,"position.end":25,"statement":"UNKNOWN"}]"#
    );
    Ok(())
}

#[test]
fn audited_macros_preserve_early_binding_load_and_run_statements() -> Result<(), Box<dyn Error>> {
    let mut early_binding_stack = Stack::new();
    early_binding_stack.exec_checked("WSAUDITMODE <% !$missing %> WSAUDIT ->JSON")?;
    assert_eq!(json_output(&mut early_binding_stack)?, "[]");
    assert_eq!(
        macro_snapshot(&mut early_binding_stack)?,
        "<% 'WSAUDITMODE%20does%20not%20support%20early%20binding.%20%28missing%29%20%28line%201%2C%20position%2015%29.' MSGFAIL %>"
    );

    let mut deferred_stack = Stack::new();
    deferred_stack.exec_checked("WSAUDITMODE <% $missing @missing %> WSAUDIT ->JSON")?;
    assert_eq!(json_output(&mut deferred_stack)?, "[]");
    assert_eq!(
        macro_snapshot(&mut deferred_stack)?,
        "<% 'missing' LOAD 'missing' 'missing' RUN %>"
    );
    Ok(())
}

#[test]
fn audited_macro_calls_and_deferred_operations_execute() -> Result<(), Box<dyn Error>> {
    let mut call_stack = Stack::new();
    call_stack.exec_checked("WSAUDITMODE <% 1 2 + %> EVAL")?;
    assert_eq!(call_stack.pop()?, Value::Long(3));

    let mut load_stack = Stack::new();
    load_stack.exec_checked("42 'value' STORE WSAUDITMODE <% $value %> EVAL")?;
    assert_eq!(load_stack.pop()?, Value::Long(42));

    let mut run_stack = Stack::new();
    run_stack.exec_checked("<% 42 %> 'macro' STORE WSAUDITMODE <% @macro %> EVAL")?;
    assert_eq!(run_stack.pop()?, Value::Long(42));
    assert_eq!(run_stack.depth(), 0, "RUN should consume its macro name");
    Ok(())
}

#[test]
fn audited_run_preserves_runtime_failures_from_secure_macros() -> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    let previous_secure_mode = stack.set_in_secure_macro(true);
    stack.exec_checked("<% DROP %> 'macro' STORE")?;
    stack.set_in_secure_macro(previous_secure_mode);

    let run_error = stack
        .exec_checked("WSAUDITMODE <% @macro %> EVAL")
        .expect_err("a runtime failure from RUN should propagate");
    assert!(run_error.to_string().contains("Empty stack."));
    assert!(
        !run_error
            .to_string()
            .contains("Exception (line 1, position 15)"),
        "runtime failures should not be wrapped as script errors"
    );
    Ok(())
}

#[test]
fn audited_failures_keep_warp_10_source_context() {
    let mut unknown_stack = Stack::new();
    let unknown_error = unknown_stack
        .exec_checked("WSAUDITMODE <% MISSING %> EVAL")
        .expect_err("executing an audited unknown function should fail");
    assert!(
        unknown_error
            .to_string()
            .contains("Unknown function MISSING (line 1, position 15).")
    );

    let mut load_stack = Stack::new();
    let load_error = load_stack
        .exec_checked("WSAUDITMODE <% $missing %> EVAL")
        .expect_err("executing an audited missing LOAD should fail");
    assert!(
        load_error
            .to_string()
            .contains("Unknown symbol 'missing' (line 1, position 15).")
    );

    let mut call_stack = Stack::new();
    let call_error = call_stack
        .exec_checked("WSAUDITMODE <% DROP %> EVAL")
        .expect_err("executing an audited failing function should fail");
    assert!(
        call_error
            .to_string()
            .contains("Exception at ''DROP' FUNCREF' in section '[TOP]' (Empty stack.)")
    );

    let mut script_failure_stack = Stack::new();
    let script_failure_error = script_failure_stack
        .exec_checked("WSAUDITMODE <% 'x' MSGFAIL %> EVAL")
        .expect_err("audited script failures should include their source position");
    assert!(
        script_failure_error
            .to_string()
            .contains("Exception (line 1, position 19).")
    );

    let mut run_stack = Stack::new();
    let run_error = run_stack
        .exec_checked("WSAUDITMODE <% @missing %> EVAL")
        .expect_err("executing an audited missing RUN should fail");
    assert!(
        run_error
            .to_string()
            .contains("Exception (line 1, position 15) (Unknown macro 'missing')")
    );

    let mut early_binding_stack = Stack::new();
    let early_binding_error = early_binding_stack
        .exec_checked("WSAUDITMODE <% !$missing %> EVAL")
        .expect_err("executing an audited early binding should fail");
    assert!(
        early_binding_error.to_string().contains(
            "WSAUDITMODE does not support early binding. (missing) (line 1, position 15)."
        )
    );

    let mut parse_failure_stack = Stack::new();
    let parse_failure_error = parse_failure_stack
        .exec_checked("WSAUDITMODE <% \"unterminated\n%> EVAL")
        .expect_err("executing an audited parse failure should fail");
    assert!(
        parse_failure_error
            .to_string()
            .contains("Cannot find end of string (line 1, position 15)")
    );
}

#[test]
fn audit_mode_ends_after_the_first_macro() {
    let mut stack = Stack::new();
    let error = stack
        .exec_checked("WSAUDITMODE <% %> <% UNKNOWN %> WSAUDIT")
        .expect_err("a later macro should be parsed outside audit mode");
    assert!(error.to_string().contains("Unknown function 'UNKNOWN'"));
}
