use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    div, px, rgb, AnyElement, Bounds, Context, Focusable, InteractiveElement, IntoElement,
    ParentElement, Pixels, Point, Styled, Window,
};
use lumia_core::Annotation;
use lumia_plugin_api::CanvasOperation;

use crate::app::LumiaApp;
use crate::i18n::{tr, TextKey};
use crate::palette::Palette;
use crate::plugin_state::{ActiveToolSettings, PluginCommand};
use crate::ui_state::AnnotationDrag;

/// Minimum rectangle size in source pixels; smaller drags are treated as a
/// mis-click and discarded.
const MIN_RECTANGLE_SIZE: f32 = 4.0;

/// The image's display rect and the pointer mapping from display-local to
/// source-image coordinates, recomputed for each pointer event.
#[derive(Debug, Clone, Copy)]
struct AnnotationGeometry {
    left: f32,
    top: f32,
    display_width: f32,
    display_height: f32,
    source_width: f32,
    source_height: f32,
}

impl AnnotationGeometry {
    fn contains(&self, pointer_x: f32, pointer_y: f32) -> bool {
        pointer_x >= self.left
            && pointer_x <= self.left + self.display_width
            && pointer_y >= self.top
            && pointer_y <= self.top + self.display_height
    }

    fn pointer_to_source(&self, pointer_x: f32, pointer_y: f32) -> (f32, f32) {
        let local_x = pointer_x - self.left;
        let local_y = pointer_y - self.top;
        let x = (local_x / self.display_width * self.source_width).clamp(0.0, self.source_width);
        let y = (local_y / self.display_height * self.source_height).clamp(0.0, self.source_height);
        (x, y)
    }
}

fn annotation_geometry_from_bounds(
    image_bounds: Option<Bounds<Pixels>>,
    fallback_display_size: Option<(f32, f32)>,
    fallback_viewer_size: (f32, f32),
    pan: (f32, f32),
    source_dimensions: (u32, u32),
) -> Option<AnnotationGeometry> {
    let source_width = source_dimensions.0 as f32;
    let source_height = source_dimensions.1 as f32;
    if source_width <= 0.0 || source_height <= 0.0 {
        return None;
    }
    if let Some(bounds) = image_bounds {
        let display_width = f32::from(bounds.size.width);
        let display_height = f32::from(bounds.size.height);
        if display_width > 0.0 && display_height > 0.0 {
            return Some(AnnotationGeometry {
                left: f32::from(bounds.origin.x),
                top: f32::from(bounds.origin.y),
                display_width,
                display_height,
                source_width,
                source_height,
            });
        }
    }
    let (display_width, display_height) = fallback_display_size?;
    if display_width <= 0.0 || display_height <= 0.0 {
        return None;
    }
    Some(AnnotationGeometry {
        left: (fallback_viewer_size.0 - display_width) / 2.0 + pan.0,
        top: (fallback_viewer_size.1 - display_height) / 2.0 + pan.1,
        display_width,
        display_height,
        source_width,
        source_height,
    })
}

fn drag_source_rect(drag: AnnotationDrag, source_dimensions: (u32, u32)) -> (f32, f32, f32, f32) {
    let max_w = source_dimensions.0 as f32;
    let max_h = source_dimensions.1 as f32;
    let x = drag.start_x.min(drag.current_x).clamp(0.0, max_w);
    let y = drag.start_y.min(drag.current_y).clamp(0.0, max_h);
    let right = drag.start_x.max(drag.current_x).clamp(0.0, max_w);
    let bottom = drag.start_y.max(drag.current_y).clamp(0.0, max_h);
    (x, y, (right - x).max(0.0), (bottom - y).max(0.0))
}

impl LumiaApp {
    pub(crate) fn render_annotation_overlay(
        &self,
        display_size: Option<(f32, f32)>,
        palette: Palette,
    ) -> Option<AnyElement> {
        self.plugins.active.as_ref()?;
        (!self.loads.is_transitioning()).then_some(())?;
        let (display_width, _) = display_size?;
        let (source_width, _) = self.viewer.display_dimensions()?;
        let scale = display_width / source_width.max(1) as f32;

        let hint = self.annotations.items().is_empty()
            && self.ui.pending_text_point.is_none()
            && self.ui.annotation_drag.is_none();
        Some(
            div()
                .id("plugin-canvas-overlay")
                .absolute()
                .inset_0()
                .children(
                    self.annotations
                        .items()
                        .iter()
                        .map(|annotation| self.render_annotation(annotation, scale)),
                )
                .children(self.ui.pending_text_point.map(|(x, y)| {
                    div()
                        .absolute()
                        .left(px(x * scale - 8.0))
                        .top(px(y * scale - 8.0))
                        .size(px(16.0))
                        .rounded_full()
                        .border_2()
                        .border_color(rgb(palette.accent))
                }))
                .children(self.ui.annotation_drag.map(|drag| {
                    let left = drag.start_x.min(drag.current_x) * scale;
                    let top = drag.start_y.min(drag.current_y) * scale;
                    let width = (drag.start_x - drag.current_x).abs() * scale;
                    let height = (drag.start_y - drag.current_y).abs() * scale;
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .h(px(height))
                        .border_1()
                        .border_dashed()
                        .border_color(rgb(palette.accent))
                }))
                .when(hint, |overlay| {
                    overlay.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .top_0()
                            .py_2()
                            .text_center()
                            .text_xs()
                            .text_color(rgb(palette.muted_text))
                            .child(tr(self.settings.language, TextKey::AnnotationPlaceHint)),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_annotation(&self, annotation: &Annotation, scale: f32) -> AnyElement {
        match annotation {
            Annotation::Text {
                text,
                x,
                y,
                font_size,
                color,
                opacity,
            } => div()
                .absolute()
                .left(px(x * scale))
                .top(px(y * scale))
                .text_size(px(font_size * scale))
                .text_color(rgb(*color))
                .opacity(*opacity)
                .child(text.clone())
                .into_any_element(),
            Annotation::Rectangle {
                x,
                y,
                width,
                height,
                stroke_width,
                color,
                opacity,
            } => {
                let stroke = (stroke_width * scale).max(1.0);
                let x = x * scale;
                let y = y * scale;
                let width = width * scale;
                let height = height * scale;
                let bar = |left: f32, top: f32, width: f32, height: f32| {
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .h(px(height))
                        .bg(rgb(*color))
                };
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .opacity(*opacity)
                    .child(bar(0.0, 0.0, width, stroke))
                    .child(bar(0.0, height - stroke, width, stroke))
                    .child(bar(0.0, 0.0, stroke, height))
                    .child(bar(width - stroke, 0.0, stroke, height))
                    .into_any_element()
            }
            Annotation::Step {
                number,
                x,
                y,
                size,
                color,
                opacity,
            } => {
                let diameter = size * scale;
                div()
                    .absolute()
                    .left(px(x * scale - diameter / 2.0))
                    .top(px(y * scale - diameter / 2.0))
                    .size(px(diameter))
                    .rounded_full()
                    .bg(rgb(*color))
                    .opacity(*opacity)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px((diameter * 0.5).max(10.0)))
                    .text_color(rgb(0xffffff))
                    .child(number.to_string())
                    .into_any_element()
            }
        }
    }

    /// Dispatches an annotation click to the active tool: records a pending
    /// text point, begins a rectangle drag, or places a numbered step badge.
    /// Returns false when the pointer misses the image so the caller can pan.
    pub(crate) fn handle_annotation_mouse_down(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .plugins
            .active
            .as_ref()
            .is_none_or(|active| active.busy)
        {
            return false;
        }
        let Some(geometry) = self.annotation_geometry(window) else {
            return false;
        };
        let pointer_x = f32::from(position.x);
        let pointer_y = f32::from(position.y);
        if !geometry.contains(pointer_x, pointer_y) {
            return false;
        }
        let (x, y) = geometry.pointer_to_source(pointer_x, pointer_y);

        match self.plugins.active_tool_settings() {
            Some(ActiveToolSettings::Text { .. }) => {
                self.ui.pending_text_point = Some((x, y));
                if let Some(input) = self.annotation_text_input.clone() {
                    input.focus_handle(cx).focus(window, cx);
                }
                cx.notify();
                true
            }
            Some(ActiveToolSettings::Rectangle { .. }) => {
                self.ui.annotation_drag = Some(AnnotationDrag {
                    start_x: x,
                    start_y: y,
                    current_x: x,
                    current_y: y,
                });
                cx.notify();
                true
            }
            Some(ActiveToolSettings::NumberedStep {
                size,
                color,
                opacity,
            }) => {
                let number = self.annotations.next_step_number();
                self.annotations.place(Annotation::Step {
                    number,
                    x,
                    y,
                    size,
                    color,
                    opacity,
                });
                self.notify_canvas_operation(
                    CanvasOperation::StepPlaced {
                        number,
                        x,
                        y,
                        size,
                        color: format!("#{:06x}", color),
                        opacity,
                    },
                    cx,
                );
                cx.notify();
                true
            }
            None => false,
        }
    }

    pub(crate) fn update_annotation_drag(&mut self, position: Point<Pixels>, window: &Window) {
        let Some(geometry) = self.annotation_geometry(window) else {
            return;
        };
        let (x, y) = geometry.pointer_to_source(f32::from(position.x), f32::from(position.y));
        if let Some(drag) = self.ui.annotation_drag.as_mut() {
            drag.current_x = x;
            drag.current_y = y;
        }
    }

    pub(crate) fn commit_annotation_rect(&mut self, _window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.ui.annotation_drag.take() else {
            return;
        };
        let Some(source_dimensions) = self.viewer.display_dimensions() else {
            cx.notify();
            return;
        };
        let (x, y, width, height) = drag_source_rect(drag, source_dimensions);
        if width < MIN_RECTANGLE_SIZE || height < MIN_RECTANGLE_SIZE {
            cx.notify();
            return;
        }
        let Some(ActiveToolSettings::Rectangle {
            stroke_width,
            color,
            opacity,
        }) = self.plugins.active_tool_settings()
        else {
            cx.notify();
            return;
        };
        self.annotations.place(Annotation::Rectangle {
            x,
            y,
            width,
            height,
            stroke_width,
            color,
            opacity,
        });
        self.notify_canvas_operation(
            CanvasOperation::RectanglePlaced {
                x,
                y,
                width,
                height,
                stroke_width,
                color: format!("#{:06x}", color),
                opacity,
            },
            cx,
        );
        cx.notify();
    }

    pub(crate) fn handle_plugin_button(
        &mut self,
        control_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match control_id {
            "undo" => {
                if self.annotations.undo() {
                    self.notify_canvas_operation(CanvasOperation::Undo, cx);
                }
            }
            "redo" => {
                if self.annotations.redo() {
                    self.notify_canvas_operation(CanvasOperation::Redo, cx);
                }
            }
            "clear" => {
                if self.annotations.clear() {
                    self.notify_canvas_operation(CanvasOperation::Cleared, cx);
                }
            }
            "export" => {
                self.export_annotation_copy(window, cx);
                return;
            }
            _ => {}
        }
        self.dispatch_plugin_ui_event(control_id.to_string(), lumia_plugin_api::UiValue::None, cx);
        cx.notify();
    }

    pub(crate) fn notify_canvas_operation(
        &self,
        operation: CanvasOperation,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.plugins.active.as_ref() else {
            return;
        };
        let commands = active.commands.clone();
        let command = PluginCommand::CanvasOperation {
            session_id: active.session_id.clone(),
            operation,
        };
        if let Err(async_channel::TrySendError::Full(command)) = commands.try_send(command) {
            cx.background_executor()
                .spawn(async move {
                    let _ = commands.send(command).await;
                })
                .detach();
        }
    }

    fn annotation_geometry(&self, window: &Window) -> Option<AnnotationGeometry> {
        let source_dimensions = self.viewer.display_dimensions()?;
        let viewport = self.viewer.viewport();
        annotation_geometry_from_bounds(
            self.ui.viewer_image_bounds,
            self.scaled_image_size(window),
            self.viewer_available_size(window),
            (viewport.pan_x, viewport.pan_y),
            source_dimensions,
        )
    }
}

#[cfg(test)]
#[path = "annotation_overlay_tests.rs"]
mod tests;
