//! Dialogs as real windows of the operating system (like HLSW's): native title bar, moved
//! and closed like any other window, instead of egui windows drawn inside the main window.
//! Same builder calls as `egui::Window`, so the dialogs only swap the type.
//!
//! Without multi-window support (some Linux setups) the dialog falls back to an egui window.

use std::hash::Hash;

use eframe::egui::{self, Frame, Margin, Ui, ViewportBuilder, ViewportClass, ViewportId};

pub struct NativeWindow<'a> {
    id: ViewportId,
    title: String,
    open: Option<&'a mut bool>,
    resizable: bool,
    /// Keeps `size` instead of fitting the content (dialogs with tabs of different sizes).
    fixed: bool,
    size: Option<egui::Vec2>,
    margin: i8,
}

impl<'a> NativeWindow<'a> {
    pub fn new(id: impl Hash + std::fmt::Debug, title: impl Into<String>) -> Self {
        Self {
            id: ViewportId::from_hash_of(("dialog", id)),
            title: title.into(),
            open: None,
            resizable: false,
            fixed: false,
            size: None,
            margin: 8,
        }
    }

    /// Closed with the title bar's ×, Escape or by setting it to false.
    pub fn open(mut self, open: &'a mut bool) -> Self {
        self.open = Some(open);
        self
    }

    /// Kept for the same calls as `egui::Window`; native windows do not collapse.
    pub fn collapsible(self, _collapsible: bool) -> Self {
        self
    }

    pub fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    /// Start size (resizable windows); others fit their content.
    pub fn default_size(mut self, size: impl Into<egui::Vec2>) -> Self {
        self.size = Some(size.into());
        self
    }

    /// Always this size, whatever the content needs.
    pub fn fixed_size(mut self, size: impl Into<egui::Vec2>) -> Self {
        self.fixed = true;
        self.default_size(size)
    }

    /// Start width; the height fits the content.
    pub fn default_width(mut self, width: f32) -> Self {
        self.size = Some(egui::vec2(width, 0.0));
        self
    }

    /// Inner margin of the window content (default 8).
    pub fn margin(mut self, margin: i8) -> Self {
        self.margin = margin;
        self
    }

    pub fn show<R>(self, ctx: &egui::Context, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
        let NativeWindow {
            id,
            title,
            open,
            resizable,
            fixed,
            size,
            margin,
        } = self;
        let fit = !resizable && !fixed;
        if open.as_deref() == Some(&false) {
            return None;
        }
        // Content size measured in the last frame: windows that are not resizable fit it.
        let memory = egui::Id::unique(("dialog_size", id));
        let measured: Option<egui::Vec2> = ctx.data(|d| d.get_temp(memory));
        // Some window managers count their title bar into the size we ask for (seen on
        // Linux desktops): the content then gets less height than asked and the buttons of a
        // message box are cut off. Measured once, added to every fitted dialog.
        let fix_id = egui::Id::unique("dialog_height_fix");
        let (fix, sent_at): (f32, Option<f64>) =
            ctx.data(|d| d.get_temp(fix_id)).unwrap_or((0.0, None));
        let now = ctx.input(|i| i.time);
        let inner = match (size, measured) {
            (Some(s), _) if fixed => s + egui::vec2(0.0, fix),
            (_, Some(m)) if fit => m + egui::vec2(0.0, fix),
            (Some(s), _) if s.y > 0.0 => s,
            (Some(s), _) => egui::vec2(s.x, 200.0),
            (None, _) => egui::vec2(360.0, 160.0),
        };
        // Centred over the main window when it opens.
        let parent = ctx.input(|i| i.viewport().outer_rect);
        let mut builder = ViewportBuilder::default()
            .with_title(title.clone())
            .with_inner_size(inner)
            .with_resizable(resizable)
            .with_minimize_button(false)
            .with_maximize_button(resizable)
            .with_icon(crate::app_icon());
        if let Some(parent) = parent {
            builder = builder.with_position(parent.center() - inner / 2.0);
        }

        let fill = ctx.global_style().visuals.panel_fill;
        let mut add = Some(add);
        let mut result = None;
        let mut close = false;
        let mut new_size = None;
        let mut shortfall = None;
        let mut native = false;
        ctx.show_viewport_immediate(id, builder, |ui, class| {
            let mut content = |ui: &mut Ui| {
                if let Some(add) = add.take() {
                    result = Some(add(ui));
                }
            };
            if class == ViewportClass::EmbeddedWindow {
                // egui already put us into an egui window inside the main window.
                content(ui);
                return;
            }
            native = true;
            crate::theme::close_popups_on_click_away(ui.ctx());
            if ui.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            egui::CentralPanel::default()
                .frame(Frame::new().fill(fill).inner_margin(Margin::same(margin)))
                .show(ui, |ui| {
                    // Measured in its own scope: the panel itself always spans the window.
                    let used = ui.scope(|ui| content(ui)).response.rect.size();
                    if fit {
                        let m = 2.0 * margin as f32;
                        let want = used + egui::vec2(m, m);
                        let want = egui::vec2(want.x.ceil(), want.y.ceil());
                        if measured.is_none_or(|old| (old - want).length() > 1.0) {
                            new_size = Some(want);
                        } else if fix == 0.0 && sent_at.is_some_and(|t| now - t > 0.3) {
                            // Asked for `want` a while ago, still smaller: the title bar.
                            let missing = want.y - ui.ctx().content_rect().height();
                            if (2.0..100.0).contains(&missing) {
                                shortfall = Some((want, missing.ceil()));
                            }
                        }
                    }
                });
        });
        if native {
            keep_on_top(ctx, id, now);
        }
        if let Some((size, missing)) = shortfall {
            ctx.data_mut(|d| d.insert_temp(fix_id, (missing, None::<f64>)));
            ctx.send_viewport_cmd_to(
                id,
                egui::ViewportCommand::InnerSize(size + egui::vec2(0.0, missing)),
            );
            ctx.request_repaint();
        }
        if let Some(size) = new_size {
            ctx.data_mut(|d| {
                d.insert_temp(memory, size);
                d.insert_temp(fix_id, (fix, Some(now)));
            });
            ctx.send_viewport_cmd_to(
                id,
                egui::ViewportCommand::InnerSize(size + egui::vec2(0.0, fix)),
            );
            ctx.request_repaint();
            // Look again once the window manager has applied the size.
            ctx.request_repaint_after(std::time::Duration::from_millis(400));
        }
        if close && let Some(open) = open {
            *open = false;
        }
        result
    }
}

/// Modal like HLSW's dialogs: while one is open, the window it was opened from takes no
/// clicks, and clicking it brings the dialog back in front instead of hiding it behind.
/// egui cannot make a viewport the child of another, so this is done by hand. Wayland lets no
/// program raise its own window: there the compositor is only asked for attention.
fn keep_on_top(ctx: &egui::Context, id: ViewportId, now: f64) {
    // An invisible layer above everything of the parent window takes its clicks, like the
    // backdrop of `egui::Modal`; as the modal layer it also keeps the keyboard focus away.
    let rect = ctx.content_rect();
    egui::Area::new(egui::Id::unique("native_dialog_modal"))
        .order(egui::Order::Debug)
        .fixed_pos(rect.min)
        .interactable(true)
        .show(ctx, |ui| {
            ui.memory_mut(|m| m.set_modal_layer(ui.layer_id()));
            ui.allocate_response(rect.size(), egui::Sense::CLICK | egui::Sense::DRAG);
        });
    if ctx.input(|i| i.viewport().focused != Some(true)) {
        return;
    }
    // The parent got the focus: hand it back, at most twice a second while the window
    // manager has not done so yet. Only if that did not help (Wayland), ask for attention:
    // on X11 the attention flag would stay on the dialog after it got the focus.
    let sent_id = egui::Id::unique(("dialog_refocus", id));
    let sent: Option<f64> = ctx.data(|d| d.get_temp(sent_id));
    if sent.is_some_and(|t| now - t < 0.5) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(sent_id, now));
    ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
    if sent.is_some_and(|t| now - t < 1.5) {
        ctx.send_viewport_cmd_to(
            id,
            egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational),
        );
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(500));
}
