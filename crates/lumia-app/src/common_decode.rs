use std::{path::PathBuf, pin::pin, time::Duration};

use futures::future::{select, Either};
use gpui_kit::{BackgroundExecutor, Context};
use lumia_core::{AnimatedImageFormat, DecodeCancellation, DecodePolicy, DecodedAnimationFrame};

use crate::{
    app::LumiaApp, image_decode_policy::MAX_ANIMATION_FRAME_BYTES, load_state::PreparedImage,
    util::format_load_error,
};

enum AnimationEvent {
    Frame(DecodedAnimationFrame),
    Error(lumia_core::ImageLoadError),
}

async fn sleep_or_cancel(
    executor: &BackgroundExecutor,
    duration: Duration,
    cancel_rx: &async_channel::Receiver<()>,
) -> bool {
    if cancel_rx.is_closed() {
        return false;
    }
    if duration.is_zero() {
        return true;
    }
    let timer = pin!(executor.timer(duration));
    let cancelled = pin!(cancel_rx.recv());
    matches!(select(timer, cancelled).await, Either::Left(_))
}

async fn recv_or_cancel(
    receiver: &async_channel::Receiver<AnimationEvent>,
    cancel_rx: &async_channel::Receiver<()>,
) -> Option<AnimationEvent> {
    if cancel_rx.is_closed() {
        return None;
    }
    let next_event = pin!(receiver.recv());
    let cancelled = pin!(cancel_rx.recv());
    match select(next_event, cancelled).await {
        Either::Left((Ok(event), _)) => Some(event),
        _ => None,
    }
}

impl LumiaApp {
    pub(crate) fn start_current_static_decode(
        &mut self,
        path: PathBuf,
        generation: u64,
        cancellation: DecodeCancellation,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let decode_path = path.clone();
            let decode_cancellation = cancellation.clone();
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    lumia_core::load_decoded_image_from_path_with_policy(
                        decode_path,
                        DecodePolicy::default(),
                        &decode_cancellation,
                    )
                    .map(PreparedImage::from_decoded)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.loads.finish_decode(generation)
                    || this.image_path() != Some(path.as_path())
                {
                    return;
                }
                match decoded {
                    Ok(image) => {
                        this.install_current_image(generation, image, None, cx);
                        this.ui.error_message = None;
                        if this.viewer.rotation_quarter_turns() != 0 {
                            this.rebuild_rotated_image(None, cx);
                        }
                    }
                    Err(lumia_core::ImageLoadError::Cancelled) => return,
                    Err(error) => {
                        this.clear_displayed_images(None, cx);
                        this.ui.error_message = Some(format_load_error(&error));
                    }
                }
                this.release_retired_images(None, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn start_current_animation_decode(
        &mut self,
        path: PathBuf,
        format: AnimatedImageFormat,
        generation: u64,
        cancellation: DecodeCancellation,
        cx: &mut Context<Self>,
    ) {
        let Some(cancel_rx) = self.loads.begin_animation(generation) else {
            return;
        };
        let (sender, receiver) = async_channel::bounded(1);
        let worker_path = path.clone();
        let worker_cancellation = cancellation.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("lumia-animation-decode".into())
            .spawn(move || {
                let result = lumia_core::stream_animation_frames(
                    &worker_path,
                    format,
                    MAX_ANIMATION_FRAME_BYTES,
                    &worker_cancellation,
                    |frame| sender.send_blocking(AnimationEvent::Frame(frame)).is_ok(),
                );
                if let Err(error) = result {
                    let _ = sender.send_blocking(AnimationEvent::Error(error));
                }
            })
        {
            self.loads.end_animation(generation);
            self.loads.finish_decode(generation);
            self.clear_displayed_images(None, cx);
            self.release_retired_images(None, cx);
            self.ui.error_message = Some(format!("Could not start animation decoder: {error}"));
            cx.notify();
            return;
        }

        cx.spawn(async move |this, cx| {
            let mut first_frame = true;
            let mut fallback_started = false;
            let mut previous_delay = Duration::ZERO;
            loop {
                if !first_frame
                    && !sleep_or_cancel(cx.background_executor(), previous_delay, &cancel_rx).await
                {
                    break;
                }
                while this
                    .read_with(cx, |this, _| {
                        this.loads.is_current(generation)
                            && !cancellation.is_cancelled()
                            && !this.window_active
                    })
                    .unwrap_or(false)
                {
                    if !sleep_or_cancel(
                        cx.background_executor(),
                        Duration::from_millis(100),
                        &cancel_rx,
                    )
                    .await
                    {
                        break;
                    }
                }
                let Some(event) = recv_or_cancel(&receiver, &cancel_rx).await else {
                    break;
                };
                let keep_running = this
                    .update(cx, |this, cx| {
                        if !this.loads.is_current(generation)
                            || this.image_path() != Some(path.as_path())
                            || cancellation.is_cancelled()
                        {
                            return false;
                        }
                        match event {
                            AnimationEvent::Frame(frame) => {
                                previous_delay = frame.delay;
                                this.install_current_image(
                                    generation,
                                    PreparedImage::from_decoded(frame.image),
                                    None,
                                    cx,
                                );
                                if first_frame {
                                    this.loads.mark_decode_ready(generation);
                                    this.ui.error_message = None;
                                }
                                if this.viewer.rotation_quarter_turns() != 0 {
                                    this.rebuild_rotated_image(None, cx);
                                }
                                this.release_retired_images(None, cx);
                                cx.notify();
                                true
                            }
                            AnimationEvent::Error(lumia_core::ImageLoadError::Cancelled) => false,
                            AnimationEvent::Error(error) => {
                                this.loads.end_animation(generation);
                                if first_frame {
                                    fallback_started = true;
                                    this.start_current_static_decode(
                                        path.clone(),
                                        generation,
                                        cancellation.clone(),
                                        cx,
                                    );
                                } else {
                                    this.loads.finish_decode(generation);
                                    this.clear_displayed_images(None, cx);
                                    this.release_retired_images(None, cx);
                                    this.ui.error_message = Some(format_load_error(&error));
                                }
                                cx.notify();
                                false
                            }
                        }
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
                first_frame = false;
            }
            drop(receiver);
            if !fallback_started {
                let _ = this.update(cx, |this, cx| {
                    if this.loads.is_current(generation) {
                        this.loads.end_animation(generation);
                        this.loads.finish_decode(generation);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
}
