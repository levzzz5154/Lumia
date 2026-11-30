use std::time::Duration;

use lumia_plugin_api::{
    CanvasOperation, CanvasOperationCommittedParams, CanvasToolState, DocumentContext, EmptyResult,
    PanelModel, PluginManifest, UiActivateParams, UiCloseParams, UiEventParams, UiSessionResult,
    UiUpdateResult, UiValue,
};
use lumia_plugin_host::{
    validate_canvas_state, validate_panel_model, validate_ui_session, InstalledPlugin,
    PluginProcess,
};

pub(crate) const PLUGIN_COMMAND_QUEUE_CAPACITY: usize = 64;
const PLUGIN_RPC_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) enum PluginCommand {
    UiEvent {
        session_id: String,
        control_id: String,
        value: UiValue,
        reply: async_channel::Sender<anyhow::Result<UiUpdateResult>>,
    },
    CanvasOperation {
        session_id: String,
        operation: CanvasOperation,
    },
    Shutdown {
        session_id: String,
    },
}

pub(super) struct StartedPluginSession {
    pub(super) plugin_id: String,
    pub(super) manifest: PluginManifest,
    pub(super) session_id: String,
    pub(super) panel: PanelModel,
    pub(super) canvas: Option<CanvasToolState>,
    pub(super) process: PluginProcess,
}

pub(super) async fn run_plugin_worker(
    mut process: PluginProcess,
    manifest: PluginManifest,
    commands: async_channel::Receiver<PluginCommand>,
) {
    while let Ok(command) = commands.recv().await {
        match command {
            PluginCommand::UiEvent {
                session_id,
                control_id,
                value,
                reply,
            } => {
                let outcome = process
                    .request_with_timeout::<_, UiUpdateResult>(
                        "ui.event",
                        UiEventParams {
                            session_id,
                            control_id,
                            value,
                        },
                        PLUGIN_RPC_TIMEOUT,
                    )
                    .map_err(anyhow::Error::from)
                    .and_then(|update| {
                        if let Err(error) = validate_panel_model(&manifest, &update.panel)
                            .and_then(|_| validate_canvas_state(&manifest, update.canvas.as_ref()))
                        {
                            process.terminate();
                            return Err(error.into());
                        }
                        Ok(update)
                    });
                let _ = reply.send(outcome).await;
            }
            PluginCommand::CanvasOperation {
                session_id,
                operation,
            } => {
                let _ = process.request_with_timeout::<_, EmptyResult>(
                    "canvas.operation_committed",
                    CanvasOperationCommittedParams {
                        session_id,
                        operation,
                    },
                    PLUGIN_RPC_TIMEOUT,
                );
            }
            PluginCommand::Shutdown { session_id } => {
                shutdown_plugin_process(process, session_id);
                return;
            }
        }
    }
    // Channel closed without explicit Shutdown: drop PluginProcess here on the
    // background executor so child.kill() + child.wait() never blocks the UI thread.
    drop(process);
}

pub(super) fn shutdown_plugin_process(mut process: PluginProcess, session_id: String) {
    let _ = process.request_with_timeout::<_, EmptyResult>(
        "ui.close",
        UiCloseParams { session_id },
        PLUGIN_RPC_TIMEOUT,
    );
    let _ = process.request_with_timeout::<_, EmptyResult>(
        "plugin.shutdown",
        EmptyResult::default(),
        PLUGIN_RPC_TIMEOUT,
    );
}

pub(super) fn start_ui_session(
    plugin: InstalledPlugin,
    panel_id: String,
    document: DocumentContext,
) -> anyhow::Result<StartedPluginSession> {
    let mut manifest: PluginManifest = plugin.manifest.clone();
    manifest.entry = plugin.entry_path();
    let mut process = PluginProcess::spawn(&manifest)?;
    process.initialize_for(&manifest)?;
    let session: UiSessionResult = process.request_with_timeout(
        "ui.activate",
        UiActivateParams {
            contribution_id: panel_id,
            document,
        },
        PLUGIN_RPC_TIMEOUT,
    )?;
    validate_ui_session(&manifest, &session)?;
    Ok(StartedPluginSession {
        plugin_id: manifest.id.clone(),
        manifest,
        session_id: session.session_id,
        panel: session.panel,
        canvas: session.canvas,
        process,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_command_channel_preserves_fifo_order() {
        let (tx, rx) = async_channel::bounded::<PluginCommand>(PLUGIN_COMMAND_QUEUE_CAPACITY);
        tx.try_send(PluginCommand::CanvasOperation {
            session_id: "s1".into(),
            operation: CanvasOperation::Undo,
        })
        .unwrap();
        tx.try_send(PluginCommand::Shutdown {
            session_id: "s1".into(),
        })
        .unwrap();

        assert!(matches!(
            rx.try_recv().unwrap(),
            PluginCommand::CanvasOperation {
                operation: CanvasOperation::Undo,
                ..
            }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            PluginCommand::Shutdown { .. }
        ));
    }
}
