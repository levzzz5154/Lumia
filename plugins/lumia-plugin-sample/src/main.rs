use lumia_plugin_api::{
    CapabilitiesResult, InitializeResult, JsonRpcRequest, JsonRpcResponse, PluginCapability,
    PluginManifest, PluginPermission, PROTOCOL_VERSION,
};
use serde_json::json;
use std::io::{self, BufRead, Write};

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                let _ = writeln!(io::stderr(), "failed to read request: {error}");
                break;
            }
        };
        let (response, shutdown) = handle_line(&line);
        if serde_json::to_writer(&mut stdout, &response).is_err()
            || writeln!(stdout).is_err()
            || stdout.flush().is_err()
        {
            break;
        }
        if shutdown {
            break;
        }
    }
}

fn handle_line(line: &str) -> (JsonRpcResponse, bool) {
    let request: JsonRpcRequest = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => {
            return (
                JsonRpcResponse::error(
                    lumia_plugin_api::RpcId::Number(0),
                    -32700,
                    format!("parse error: {error}"),
                ),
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
        "image.probe" => JsonRpcResponse::result(
            request.id,
            json!({
                "can_decode": false,
                "format_name": null,
                "width": null,
                "height": null,
                "is_hdr": false
            }),
        ),
        "plugin.shutdown" => {
            return (
                JsonRpcResponse::result(
                    request.id,
                    json!(lumia_plugin_api::EmptyResult::default()),
                ),
                true,
            );
        }
        method => JsonRpcResponse::error(request.id, -32601, format!("unknown method: {method}")),
    };
    (response, false)
}

fn manifest() -> PluginManifest {
    PluginManifest {
        id: "lumia.sample".to_string(),
        name: "Lumia Sample Plugin".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        entry: "lumia-plugin-sample".into(),
        capabilities: vec![PluginCapability::Probe],
        permissions: vec![
            PluginPermission::ReadInputPath,
            PluginPermission::WriteTemporaryOutput,
        ],
        supported_inputs: vec!["image/png".to_string(), "image/jpeg".to_string()],
        supported_extensions: vec!["png".to_string(), "jpg".to_string(), "jpeg".to_string()],
        supported_outputs: vec!["image/png".to_string()],
        contributions: Default::default(),
        assets: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_signals_loop_exit() {
        let (_, shutdown) =
            handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"plugin.shutdown","params":{}}"#);
        assert!(shutdown);
    }
}
