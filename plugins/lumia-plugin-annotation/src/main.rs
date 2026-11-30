use std::io::{self, BufRead, Write};

use lumia_plugin_api::{
    CanvasOperation, CanvasOperationCommittedParams, CanvasToolContribution, CanvasToolKind,
    CanvasToolSettings, CanvasToolState, CapabilitiesResult, CommandContribution, EmptyResult,
    InitializeResult, JsonRpcRequest, JsonRpcResponse, MenuContribution, PanelContribution,
    PluginCapability, PluginContributions, PluginIcon, PluginManifest, RpcId, UiActivateParams,
    UiEventParams, UiSessionResult, UiUpdateResult, UiValue, PROTOCOL_VERSION,
};
use serde_json::json;

const SESSION_ID: &str = "annotation-session";
const MAX_RPC_REQUEST_BYTES: usize = 1024 * 1024;

mod panel;
mod sizing;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Text,
    Rectangle,
    NumberedStep,
}

fn tool_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Text => "text",
        Tool::Rectangle => "rectangle",
        Tool::NumberedStep => "numbered_step",
    }
}

#[derive(Clone)]
struct AnnotationState {
    tool: Tool,
    font_size: f32,
    stroke_width: f32,
    badge_size: f32,
    color: String,
    opacity: f32,
    annotation_count: usize,
    redo_depth: usize,
}

impl Default for AnnotationState {
    fn default() -> Self {
        Self {
            tool: Tool::Text,
            font_size: 24.0,
            stroke_width: 4.0,
            badge_size: 24.0,
            color: "#ff3b30".to_string(),
            opacity: 1.0,
            annotation_count: 0,
            redo_depth: 0,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BoundedLine {
    Line(String),
    Oversized,
    Eof,
}

fn main() {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut stdout = io::stdout();
    let mut state = AnnotationState::default();
    run_session(&mut reader, &mut stdout, &mut state, MAX_RPC_REQUEST_BYTES);
}

fn run_session(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    state: &mut AnnotationState,
    max_line_bytes: usize,
) {
    loop {
        let (response, shutdown) = match read_bounded_line(reader, max_line_bytes) {
            Ok(BoundedLine::Line(line)) => handle_line(&line, state),
            Ok(BoundedLine::Oversized) => (
                JsonRpcResponse::error(
                    RpcId::Number(0),
                    -32600,
                    "request exceeds maximum size limit",
                ),
                false,
            ),
            Ok(BoundedLine::Eof) | Err(_) => break,
        };
        if serde_json::to_writer(&mut *writer, &response).is_err()
            || writeln!(writer).is_err()
            || writer.flush().is_err()
        {
            break;
        }
        if shutdown {
            break;
        }
    }
}

fn read_bounded_line(reader: &mut impl BufRead, maximum_bytes: usize) -> io::Result<BoundedLine> {
    let mut bytes = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if oversized {
                return Ok(BoundedLine::Oversized);
            }
            if bytes.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            break;
        }
        let newline_pos = available.iter().position(|byte| *byte == b'\n');
        let take = newline_pos.map_or(available.len(), |pos| pos + 1);
        if !oversized {
            if bytes.len().saturating_add(take) > maximum_bytes {
                oversized = true;
                bytes.clear();
                bytes.shrink_to_fit();
            } else {
                bytes.extend_from_slice(&available[..take]);
            }
        }
        reader.consume(take);
        if newline_pos.is_some() {
            break;
        }
    }
    if oversized {
        return Ok(BoundedLine::Oversized);
    }
    if bytes.ends_with(b"\n") {
        bytes.pop();
        if bytes.ends_with(b"\r") {
            bytes.pop();
        }
    }
    String::from_utf8(bytes)
        .map(BoundedLine::Line)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn handle_line(line: &str, state: &mut AnnotationState) -> (JsonRpcResponse, bool) {
    let request: JsonRpcRequest = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => {
            return (
                JsonRpcResponse::error(RpcId::Number(0), -32700, format!("parse error: {error}")),
                false,
            );
        }
    };

    let response = match request.method.as_str() {
        "plugin.initialize" => JsonRpcResponse::result(
            request.id,
            json!(InitializeResult {
                protocol_version: PROTOCOL_VERSION,
                manifest: manifest(),
            }),
        ),
        "plugin.capabilities" => JsonRpcResponse::result(
            request.id,
            json!(CapabilitiesResult {
                capabilities: manifest().capabilities,
            }),
        ),
        "ui.activate" => match serde_json::from_value::<UiActivateParams>(request.params) {
            Ok(params) if params.contribution_id == "annotation.panel" => {
                apply_image_dimension_defaults(
                    state,
                    params.document.width,
                    params.document.height,
                );
                state.annotation_count = 0;
                state.redo_depth = 0;
                JsonRpcResponse::result(
                    request.id,
                    json!(UiSessionResult {
                        session_id: SESSION_ID.to_string(),
                        panel: panel::panel_model(state),
                        canvas: Some(canvas_state(state)),
                    }),
                )
            }
            _ => JsonRpcResponse::error(request.id, -32602, "invalid activation parameters"),
        },
        "ui.event" => match serde_json::from_value::<UiEventParams>(request.params) {
            Ok(params) if params.session_id == SESSION_ID => {
                apply_event(state, &params);
                JsonRpcResponse::result(
                    request.id,
                    json!(UiUpdateResult {
                        panel: panel::panel_model(state),
                        canvas: Some(canvas_state(state)),
                    }),
                )
            }
            _ => JsonRpcResponse::error(request.id, -32602, "invalid UI event"),
        },
        "canvas.operation_committed" => {
            match serde_json::from_value::<CanvasOperationCommittedParams>(request.params) {
                Ok(params) if params.session_id == SESSION_ID => {
                    apply_canvas_operation(state, &params.operation);
                    JsonRpcResponse::result(request.id, json!(EmptyResult::default()))
                }
                _ => JsonRpcResponse::error(request.id, -32602, "invalid canvas operation"),
            }
        }
        "ui.close" => {
            state.annotation_count = 0;
            state.redo_depth = 0;
            JsonRpcResponse::result(request.id, json!(EmptyResult::default()))
        }
        "plugin.shutdown" => {
            return (
                JsonRpcResponse::result(request.id, json!(EmptyResult::default())),
                true,
            );
        }
        method => JsonRpcResponse::error(request.id, -32601, format!("unknown method: {method}")),
    };
    (response, false)
}

fn apply_image_dimension_defaults(state: &mut AnnotationState, width: u32, height: u32) {
    let defaults = sizing::defaults_for_image(width, height);
    state.font_size = defaults.font_size;
    state.stroke_width = defaults.stroke_width;
    state.badge_size = defaults.badge_size;
}

fn apply_canvas_operation(state: &mut AnnotationState, operation: &CanvasOperation) {
    match operation {
        CanvasOperation::TextPlaced { .. }
        | CanvasOperation::RectanglePlaced { .. }
        | CanvasOperation::StepPlaced { .. } => {
            state.annotation_count = state.annotation_count.saturating_add(1);
            state.redo_depth = 0;
        }
        CanvasOperation::Undo => {
            if state.annotation_count > 0 {
                state.annotation_count -= 1;
                state.redo_depth = state.redo_depth.saturating_add(1);
            }
        }
        CanvasOperation::Redo => {
            if state.redo_depth > 0 {
                state.redo_depth -= 1;
                state.annotation_count = state.annotation_count.saturating_add(1);
            }
        }
        CanvasOperation::Cleared => {
            if state.annotation_count > 0 {
                state.redo_depth = state.annotation_count;
                state.annotation_count = 0;
            }
        }
    }
}

fn apply_event(state: &mut AnnotationState, event: &UiEventParams) {
    match (event.control_id.as_str(), &event.value) {
        ("tool", UiValue::String(value)) => {
            state.tool = match value.as_str() {
                "rectangle" => Tool::Rectangle,
                "numbered_step" => Tool::NumberedStep,
                _ => Tool::Text,
            }
        }
        ("font_size", UiValue::Number(value)) => state.font_size = value.clamp(8.0, 256.0),
        ("stroke_width", UiValue::Number(value)) => state.stroke_width = value.clamp(1.0, 64.0),
        ("badge_size", UiValue::Number(value)) => state.badge_size = value.clamp(12.0, 96.0),
        ("color", UiValue::String(value)) if valid_color(value) => state.color.clone_from(value),
        ("opacity", UiValue::Number(value)) => state.opacity = value.clamp(0.1, 1.0),
        _ => {}
    }
}

fn canvas_state(state: &AnnotationState) -> CanvasToolState {
    let (tool_id, settings) = match state.tool {
        Tool::Text => (
            "annotation.text",
            CanvasToolSettings::Text {
                font_size: state.font_size,
                color: state.color.clone(),
                opacity: state.opacity,
            },
        ),
        Tool::Rectangle => (
            "annotation.rectangle",
            CanvasToolSettings::Rectangle {
                stroke_width: state.stroke_width,
                color: state.color.clone(),
                opacity: state.opacity,
            },
        ),
        Tool::NumberedStep => (
            "annotation.numbered_step",
            CanvasToolSettings::NumberedStep {
                size: state.badge_size,
                color: state.color.clone(),
                opacity: state.opacity,
            },
        ),
    };
    CanvasToolState {
        tool_id: tool_id.to_string(),
        settings,
    }
}

fn manifest() -> PluginManifest {
    PluginManifest {
        id: "lumia.annotation".to_string(),
        name: "Lumia Annotation".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        entry: executable_name().into(),
        capabilities: vec![
            PluginCapability::UiContributions,
            PluginCapability::CanvasOverlay,
        ],
        permissions: Vec::new(),
        supported_inputs: Vec::new(),
        supported_extensions: Vec::new(),
        supported_outputs: vec![
            "image/png".to_string(),
            "image/jpeg".to_string(),
            "image/webp".to_string(),
        ],
        contributions: PluginContributions {
            commands: vec![CommandContribution {
                id: "annotation.open".to_string(),
                label: panel::text("Annotate", "标注"),
                icon: PluginIcon::Annotation,
                requires_document: true,
            }],
            viewer_context_menu: vec![MenuContribution {
                id: "annotation.context_menu".to_string(),
                command_id: "annotation.open".to_string(),
                group: 10,
                order: 10,
            }],
            right_panels: vec![PanelContribution {
                id: "annotation.panel".to_string(),
                command_id: "annotation.open".to_string(),
                title: panel::text("Annotation", "标注"),
            }],
            canvas_tools: vec![
                CanvasToolContribution {
                    id: "annotation.text".to_string(),
                    label: panel::text("Text", "文字"),
                    icon: PluginIcon::Text,
                    kind: CanvasToolKind::Text,
                },
                CanvasToolContribution {
                    id: "annotation.rectangle".to_string(),
                    label: panel::text("Rectangle", "矩形框"),
                    icon: PluginIcon::Rectangle,
                    kind: CanvasToolKind::Rectangle,
                },
                CanvasToolContribution {
                    id: "annotation.numbered_step".to_string(),
                    label: panel::text("Numbered step", "数字步骤"),
                    icon: PluginIcon::NumberedStep,
                    kind: CanvasToolKind::NumberedStep,
                },
            ],
        },
        assets: Vec::new(),
    }
}

fn valid_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn executable_name() -> &'static str {
    if cfg!(windows) {
        "lumia-plugin-annotation.exe"
    } else {
        "lumia-plugin-annotation"
    }
}
