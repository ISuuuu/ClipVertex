//! Frozen view layer (100% visual parity with the reference project).
//!
//! Views only consume [`UiRenderModel`] and write layout geometry into
//! [`FrameLayoutOutput`]. Internally a small [`ViewCtx`] bundles the read-only
//! model with the mutable layout output and mirrors the few transient fields the
//! reference views mutated directly (`scroll_y`, hover geometry, caret anchor),
//! so the ported drawing code stays line-for-line identical.

#![allow(clippy::too_many_arguments)]

pub mod centered_view;
pub mod icons;
pub mod pin_paint;
pub mod preview_paint;
pub mod sidebar_view;
pub mod template_paint;
pub mod text_input;
pub mod widgets;

use std::ops::Deref;

use crate::contracts::{FrameLayoutOutput, RectF, UiCommand, UiRenderModel};

/// Drawing context passed to the adapted (otherwise verbatim) reference code.
pub struct ViewCtx<'a, 'b> {
    pub model: &'a UiRenderModel<'b>,
    pub out: &'a mut FrameLayoutOutput,

    pub list_scroll_y: f32,
    pub list_max_scroll: f32,
    pub settings_scroll_y: f32,
    pub settings_max_scroll: f32,
    pub actions_scroll_y: f32,
    pub actions_max_scroll: f32,
    pub pills_scroll_x: f32,
    pub pills_max_scroll_x: f32,

    pub hovered_card_idx: Option<usize>,
    pub hovered_card_rect: Option<RectF>,
    pub caret_anchor_dip: (f32, f32),
}

impl<'a, 'b> ViewCtx<'a, 'b> {
    pub fn new(model: &'a UiRenderModel<'b>, out: &'a mut FrameLayoutOutput) -> Self {
        Self {
            list_scroll_y: model.list_scroll_y,
            list_max_scroll: model.list_max_scroll,
            settings_scroll_y: model.settings_scroll_y,
            settings_max_scroll: model.settings_max_scroll,
            actions_scroll_y: model.actions_scroll_y,
            actions_max_scroll: model.actions_max_scroll,
            pills_scroll_x: model.pills_scroll_x,
            pills_max_scroll_x: model.pills_max_scroll_x,
            hovered_card_idx: None,
            hovered_card_rect: None,
            caret_anchor_dip: model.caret_anchor_dip,
            model,
            out,
        }
    }

    pub fn begin_frame(&mut self) {
        self.out.hit_zones.clear();
        self.out.hit_clip_stack.clear();
        self.hovered_card_idx = None;
        self.hovered_card_rect = None;
    }

    pub fn finish(&mut self) {
        self.out.list_max_scroll = self.list_max_scroll;
        self.out.settings_max_scroll = self.settings_max_scroll;
        self.out.actions_max_scroll = self.actions_max_scroll;
        self.out.pills_max_scroll_x = self.pills_max_scroll_x;
        self.out.hovered_card_rect = self.hovered_card_rect;
        self.out.caret_anchor_dip = self.caret_anchor_dip;
        if let Some(idx) = self.hovered_card_idx {
            self.out.hovered_card_id = self.model.cards.get(idx).map(|c| c.id);
        }
    }

    pub fn push_hit(&mut self, rect: RectF, command: UiCommand, hand_cursor: bool) {
        self.out.push_hit(rect, command, hand_cursor);
    }

    pub fn push_card_hit(&mut self, rect: RectF, idx: usize) {
        self.out.push_card_hit(rect, idx);
    }

    pub fn push_hit_clip(&mut self, rect: RectF) {
        self.out.push_hit_clip(rect);
    }

    pub fn pop_hit_clip(&mut self) {
        self.out.pop_hit_clip();
    }

    pub fn lang(&self) -> &'b str {
        self.model.lang()
    }

    pub fn multi_select_position(&self, id: i64) -> Option<usize> {
        self.model.multi_select_position(id)
    }

    pub fn toast_message(&self) -> Option<&'b str> {
        self.model.toast
    }

    /// Pairing URL for the LAN overlay. The frozen `LanView` contract has no
    /// dedicated `active_ip` field, so `status` carries either the full URL or
    /// the host address (host-provided); `port` and `session_token` are used to
    /// rebuild the documented reference URL shape.
    pub fn lan_pairing_url(&self) -> String {
        let Some(lan) = self.model.lan else {
            return String::new();
        };
        if lan.status.contains("://") {
            lan.status.to_string()
        } else if lan.status.is_empty() {
            format!("http://127.0.0.1:{}/?t={}", lan.port, lan.session_token)
        } else {
            format!(
                "http://{}:{}/?t={}",
                lan.status, lan.port, lan.session_token
            )
        }
    }
}

impl<'a, 'b> Deref for ViewCtx<'a, 'b> {
    type Target = UiRenderModel<'b>;

    fn deref(&self) -> &Self::Target {
        self.model
    }
}
