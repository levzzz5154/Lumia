use gpui_kit::{
    div, img, px, rgb, AnyElement, Bounds, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, Pixels, Styled, StyledImage, Window,
};
use lumia_core::ViewportState;

use super::{pane_resample_key, ComparisonState};
use crate::app::LumiaApp;
use crate::display_resample::pane_fit_scale;
use crate::load_state::PreparedImage;
use crate::palette::Palette;
use crate::util::status_message;

impl LumiaApp {
    pub(crate) fn render_comparison(&self, window: &Window, palette: Palette) -> AnyElement {
        let Some(state) = self.comparison.as_ref() else {
            return div().into_any_element();
        };
        let left = self
            .loads
            .display_image(self.viewer.rotation_quarter_turns());
        let right = state.display_image();
        let left_viewport = self.viewer.viewport();
        let right_viewport = &state.viewport;
        let filter = self.settings.resample_filter;

        let left_override = left
            .as_ref()
            .zip(self.image_path())
            .and_then(|(base, path)| {
                pane_resample_key(
                    self.viewer
                        .display_dimensions()
                        .unwrap_or_else(|| base.dimensions()),
                    path,
                    filter,
                    self.viewer.rotation_quarter_turns(),
                    left_viewport,
                    state.left_pane_bounds,
                )
            })
            .and_then(|key| state.left_resample.ready(&key));
        let right_override = right
            .and_then(|base| {
                pane_resample_key(
                    base.dimensions(),
                    &state.path,
                    filter,
                    state.rotation_quarter_turns,
                    right_viewport,
                    state.right_pane_bounds,
                )
            })
            .and_then(|key| state.right_resample.ready(&key));

        let window_size = window.viewport_size();
        let fallback_pane_size = gpui_kit::size(
            px(f32::from(window_size.width) / 2.0),
            px(f32::from(window_size.height)),
        );
        let left_pane_size = state
            .left_pane_bounds
            .map_or(fallback_pane_size, |b| b.size);
        let right_pane_size = state
            .right_pane_bounds
            .map_or(fallback_pane_size, |b| b.size);

        let pane = |id: &'static str,
                    status_id: &'static str,
                    image: Option<PreparedImage>,
                    source_dims: (u32, u32),
                    viewport: &ViewportState,
                    pane_size: gpui_kit::Size<Pixels>,
                    active: bool,
                    capture: Option<(gpui_kit::WeakEntity<LumiaApp>, bool)>,
                    empty_message: Option<&str>,
                    tiled: Option<AnyElement>| {
            let mut pane_div = div()
                .flex_1()
                .h_full()
                .relative()
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center();
            if let Some((handle, is_right)) = capture {
                pane_div = pane_div.on_children_prepainted(move |bounds, _, cx| {
                    if let Some(bounds) = bounds.first() {
                        let _ = handle.update(cx, |this, _| {
                            if let Some(state) = this.comparison.as_mut() {
                                let slot = if is_right {
                                    &mut state.right_image_bounds
                                } else {
                                    &mut state.left_image_bounds
                                };
                                *slot = Some(*bounds);
                            }
                        });
                    }
                });
            }
            let mut pane_div = pane_div.id(id);
            let scale = if viewport.fit_mode == lumia_core::FitMode::FitToWindow {
                pane_fit_scale(pane_size, source_dims)
            } else {
                viewport.zoom
            };
            if let Some(image) = image {
                pane_div = pane_div.child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .left(px(viewport.pan_x))
                        .top(px(viewport.pan_y))
                        .w(px(source_dims.0 as f32 * scale))
                        .h(px(source_dims.1 as f32 * scale))
                        .child(tiled.unwrap_or_else(|| {
                            img(image.render_image())
                                .size_full()
                                .object_fit(ObjectFit::Contain)
                                .into_any_element()
                        })),
                );
            } else {
                pane_div = pane_div.child(status_message(
                    status_id,
                    empty_message.unwrap_or("Loading image..."),
                    palette.muted_text,
                ));
            }
            if active {
                pane_div = pane_div.border_2().border_color(rgb(palette.accent));
            }
            pane_div.into_any_element()
        };

        let left_source_dims = self.viewer.display_dimensions();
        let right_source_dims = right.map(PreparedImage::dimensions);
        let right = state.display_image().cloned();
        let left_rot = self.viewer.rotation_quarter_turns();
        let left_override = left_override.or_else(|| {
            self.image_path().and_then(|path| {
                if left_rot.is_multiple_of(4) {
                    state.left_resample.latest_for(path)
                } else {
                    state.left_resample.latest_for_rotation(path, left_rot)
                }
            })
        });
        let left_tiled = if self
            .gpu_display
            .comparison_includes(crate::display_resample::ResampleSlot::ComparisonLeft)
        {
            Some(div().size_full().into_any_element())
        } else if let Some(magic) = self.render_magic_content(
            crate::display_resample::ResampleSlot::ComparisonLeft,
            window,
        ) {
            Some(magic)
        } else if left_override.is_some() {
            None
        } else {
            self.render_large_image_content(window)
        };
        let right_tiled = if self
            .gpu_display
            .comparison_includes(crate::display_resample::ResampleSlot::ComparisonRight)
        {
            Some(div().size_full().into_any_element())
        } else {
            self.render_magic_content(
                crate::display_resample::ResampleSlot::ComparisonRight,
                window,
            )
        };
        let left_pane = pane(
            "comparison-left",
            "comparison-left-status",
            left_override.or_else(|| left.cloned()),
            left_source_dims.unwrap_or((1, 1)),
            left_viewport,
            left_pane_size,
            state.individual_target == Some(false),
            Some((self.self_handle.clone(), false)),
            None,
            left_tiled,
        );
        let right_pane = pane(
            "comparison-right",
            "comparison-right-status",
            right_override
                .or_else(|| {
                    state
                        .right_resample
                        .latest_for_rotation(&state.path, state.rotation_quarter_turns)
                })
                .or_else(|| right.clone()),
            right_source_dims.unwrap_or((1, 1)),
            right_viewport,
            right_pane_size,
            state.individual_target == Some(true),
            Some((self.self_handle.clone(), true)),
            state.error.as_deref(),
            right_tiled,
        );

        let capture = self.self_handle.clone();
        let wrap = |element: AnyElement,
                    pick: fn(&mut ComparisonState) -> &mut Option<Bounds<Pixels>>,
                    handle: gpui_kit::WeakEntity<LumiaApp>| {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .on_children_prepainted(move |bounds, _, cx| {
                    if let Some(bounds) = bounds.first() {
                        let _ = handle.update(cx, |this, cx| {
                            if let Some(state) = this.comparison.as_mut() {
                                let slot = pick(state);
                                if *slot != Some(*bounds) {
                                    *slot = Some(*bounds);
                                    cx.notify();
                                }
                            }
                        });
                    }
                })
                .child(element)
        };

        div()
            .id("comparison-view")
            .size_full()
            .relative()
            .flex()
            .bg(rgb(palette.viewer_bg))
            .children(self.render_comparison_gpu_composite())
            .child(wrap(
                left_pane,
                |s| &mut s.left_pane_bounds,
                capture.clone(),
            ))
            .child(div().w(px(1.0)).h_full().bg(rgb(palette.border)))
            .child(wrap(right_pane, |s| &mut s.right_pane_bounds, capture))
            .into_any_element()
    }
}
