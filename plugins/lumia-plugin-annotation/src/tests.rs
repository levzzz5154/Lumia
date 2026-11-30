use lumia_plugin_api::{PanelControl, PanelModel, RpcId};

use super::*;

fn event(control_id: &str, value: UiValue) -> UiEventParams {
    UiEventParams {
        session_id: SESSION_ID.to_string(),
        control_id: control_id.to_string(),
        value,
    }
}

fn find_control<'a>(panel: &'a PanelModel, id: &str) -> Option<&'a PanelControl> {
    panel
        .sections
        .iter()
        .flat_map(|section| section.controls.iter())
        .find(|control| control.id() == id)
}

fn button_enabled(panel: &PanelModel, id: &str) -> bool {
    match find_control(panel, id) {
        Some(PanelControl::Button { enabled, .. }) => *enabled,
        other => panic!("expected button {id}, found {other:?}"),
    }
}

fn commit_line(operation: CanvasOperation) -> String {
    serde_json::to_string(&JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: RpcId::Number(2),
        method: "canvas.operation_committed".to_string(),
        params: json!(CanvasOperationCommittedParams {
            session_id: SESSION_ID.to_string(),
            operation,
        }),
    })
    .unwrap()
}

#[test]
fn panel_events_update_bounded_marker_state() {
    let mut state = AnnotationState::default();
    apply_event(&mut state, &event("font_size", UiValue::Number(500.0)));
    assert_eq!(state.font_size, 256.0);
    apply_event(&mut state, &event("font_size", UiValue::Number(12.0)));
    assert_eq!(state.font_size, 12.0);
    apply_event(&mut state, &event("opacity", UiValue::Number(2.0)));
    assert_eq!(state.opacity, 1.0);

    let panel = panel::panel_model(&state);
    assert!(matches!(
        find_control(&panel, "font_size"),
        Some(PanelControl::Slider { value: 12.0, .. })
    ));
}

#[test]
fn tool_select_switches_canvas_settings_variant() {
    let mut state = AnnotationState::default();
    apply_event(
        &mut state,
        &event("tool", UiValue::String("rectangle".to_string())),
    );
    assert!(matches!(
        canvas_state(&state).settings,
        CanvasToolSettings::Rectangle { .. }
    ));
    assert_eq!(canvas_state(&state).tool_id, "annotation.rectangle");

    apply_event(
        &mut state,
        &event("tool", UiValue::String("numbered_step".to_string())),
    );
    assert!(matches!(
        canvas_state(&state).settings,
        CanvasToolSettings::NumberedStep { size: 24.0, .. }
    ));
    assert_eq!(canvas_state(&state).tool_id, "annotation.numbered_step");
}

#[test]
fn panel_controls_adapt_to_the_selected_tool() {
    let mut state = AnnotationState::default();
    apply_event(
        &mut state,
        &event("tool", UiValue::String("rectangle".to_string())),
    );
    let panel = panel::panel_model(&state);
    assert!(find_control(&panel, "stroke_width").is_some());
    assert!(find_control(&panel, "font_size").is_none());
    assert!(find_control(&panel, "badge_size").is_none());

    apply_event(
        &mut state,
        &event("tool", UiValue::String("numbered_step".to_string())),
    );
    let panel = panel::panel_model(&state);
    assert!(find_control(&panel, "badge_size").is_some());
    assert!(find_control(&panel, "stroke_width").is_none());
}

#[test]
fn manifest_declares_three_canvas_tools_and_no_assets() {
    let manifest = manifest();
    assert!(manifest
        .capabilities
        .contains(&PluginCapability::UiContributions));
    assert!(manifest
        .capabilities
        .contains(&PluginCapability::CanvasOverlay));
    assert_eq!(manifest.contributions.canvas_tools.len(), 3);
    assert!(manifest.assets.is_empty());
}

fn activate_line(width: u32, height: u32) -> String {
    serde_json::to_string(&JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: RpcId::Number(1),
        method: "ui.activate".to_string(),
        params: json!({
            "contribution_id": "annotation.panel",
            "document": {
                "document_id": "doc",
                "width": width,
                "height": height,
                "rotation_quarter_turns": 0,
            },
        }),
    })
    .unwrap()
}

#[test]
fn ui_activate_applies_image_sized_defaults() {
    let mut state = AnnotationState::default();
    let (response, _) = handle_line(&activate_line(8000, 6000), &mut state);

    let session: UiSessionResult =
        serde_json::from_value(response.result.expect("activation should succeed")).unwrap();
    assert!(matches!(
        session.canvas.expect("canvas should be present").settings,
        CanvasToolSettings::Text {
            font_size: 96.0,
            ..
        }
    ));
    assert_eq!(state.stroke_width, 16.0);
    assert_eq!(state.badge_size, 80.0);

    let panel = panel::panel_model(&state);
    assert!(matches!(
        find_control(&panel, "font_size"),
        Some(PanelControl::Slider { value: 96.0, .. })
    ));
}

#[test]
fn ui_activate_rejects_unknown_contribution() {
    let mut state = AnnotationState::default();
    let line = serde_json::to_string(&JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: RpcId::Number(1),
        method: "ui.activate".to_string(),
        params: json!({
            "contribution_id": "other.panel",
            "document": {
                "document_id": "doc",
                "width": 8000,
                "height": 6000,
                "rotation_quarter_turns": 0,
            },
        }),
    })
    .unwrap();
    let (response, _) = handle_line(&line, &mut state);

    assert_eq!(
        response.error.map(|error| error.code),
        Some(-32602),
        "unknown panel should be rejected"
    );
    assert_eq!(state.font_size, 24.0);
    assert_eq!(state.stroke_width, 4.0);
    assert_eq!(state.badge_size, 24.0);
}

#[test]
fn user_slider_adjustment_overrides_adaptive_defaults() {
    let mut state = AnnotationState::default();
    handle_line(&activate_line(8000, 6000), &mut state);
    assert_eq!(state.font_size, 96.0);

    apply_event(&mut state, &event("font_size", UiValue::Number(40.0)));
    assert_eq!(state.font_size, 40.0);
}

#[test]
fn history_buttons_reflect_committed_annotation_counts() {
    let mut state = AnnotationState::default();
    handle_line(&activate_line(1000, 1000), &mut state);

    let initial = panel::panel_model(&state);
    assert!(!button_enabled(&initial, "undo"));
    assert!(!button_enabled(&initial, "redo"));
    assert!(!button_enabled(&initial, "clear"));
    assert!(!button_enabled(&initial, "export"));

    // Place two annotations.
    handle_line(
        &commit_line(CanvasOperation::TextPlaced {
            text: "hi".into(),
            x: 10.0,
            y: 20.0,
            font_size: 24.0,
            color: "#ff3b30".into(),
            opacity: 1.0,
        }),
        &mut state,
    );
    handle_line(
        &commit_line(CanvasOperation::RectanglePlaced {
            x: 0.0,
            y: 0.0,
            width: 50.0,
            height: 40.0,
            stroke_width: 4.0,
            color: "#ff3b30".into(),
            opacity: 1.0,
        }),
        &mut state,
    );
    let after_place = panel::panel_model(&state);
    assert!(button_enabled(&after_place, "undo"));
    assert!(!button_enabled(&after_place, "redo"));
    assert!(button_enabled(&after_place, "clear"));
    assert!(button_enabled(&after_place, "export"));

    // Undo one: both undo and redo are available.
    handle_line(&commit_line(CanvasOperation::Undo), &mut state);
    let after_one_undo = panel::panel_model(&state);
    assert!(button_enabled(&after_one_undo, "undo"));
    assert!(button_enabled(&after_one_undo, "redo"));
    assert!(button_enabled(&after_one_undo, "clear"));
    assert!(button_enabled(&after_one_undo, "export"));

    // Undo the second: only redo remains enabled.
    handle_line(&commit_line(CanvasOperation::Undo), &mut state);
    let after_two_undos = panel::panel_model(&state);
    assert!(!button_enabled(&after_two_undos, "undo"));
    assert!(button_enabled(&after_two_undos, "redo"));
    assert!(!button_enabled(&after_two_undos, "clear"));
    assert!(!button_enabled(&after_two_undos, "export"));

    // Redo one, then place a new step (clears redo stack).
    handle_line(&commit_line(CanvasOperation::Redo), &mut state);
    assert_eq!((state.annotation_count, state.redo_depth), (1, 1));
    handle_line(
        &commit_line(CanvasOperation::StepPlaced {
            number: 1,
            x: 5.0,
            y: 5.0,
            size: 24.0,
            color: "#ff3b30".into(),
            opacity: 1.0,
        }),
        &mut state,
    );
    let after_new_branch = panel::panel_model(&state);
    assert!(button_enabled(&after_new_branch, "undo"));
    assert!(!button_enabled(&after_new_branch, "redo"));

    // Clear moves all active annotations to redo depth.
    handle_line(&commit_line(CanvasOperation::Cleared), &mut state);
    let after_clear = panel::panel_model(&state);
    assert!(!button_enabled(&after_clear, "undo"));
    assert!(button_enabled(&after_clear, "redo"));
    assert!(!button_enabled(&after_clear, "clear"));
    assert!(!button_enabled(&after_clear, "export"));
    assert_eq!((state.annotation_count, state.redo_depth), (0, 2));
}

#[test]
fn bounded_stdin_rejects_oversized_requests_and_recovers() {
    let oversized = "x".repeat(256);
    let shutdown = r#"{"jsonrpc":"2.0","id":7,"method":"plugin.shutdown","params":{}}"#;
    let input = format!("{oversized}\n{shutdown}\n");
    let mut reader = io::Cursor::new(input.as_bytes());
    let mut output = Vec::new();
    let mut state = AnnotationState::default();

    run_session(&mut reader, &mut output, &mut state, 128);

    let text = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);

    let first: JsonRpcResponse = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first.error.as_ref().map(|err| err.code), Some(-32600));

    let second: JsonRpcResponse = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(second.id, RpcId::Number(7));
    assert!(second.error.is_none());
}
