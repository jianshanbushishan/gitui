//! Single-source-of-truth overlay registry guaranteeing that Z-order drawing
//! (bottom-to-top) and event dispatch (top-to-bottom) can never diverge.

use crate::components::{Component, DrawableComponent};
use anyhow::Result;
use ratatui::{layout::Rect, Frame};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayKind {
	/// Replaces the underlying tab view (e.g. `InspectCommit`, `Blame`, `FileRevlog`).
	Fullscreen,
	/// Floats above dimmed background content (e.g. Confirm, Commit, Options).
	Modal,
}

/// Blanket supertrait unifying [`Component`] and [`DrawableComponent`] for
/// type-erased overlay slices without requiring boilerplate per popup.
pub trait OverlayView: Component + DrawableComponent {}

impl<T: Component + DrawableComponent> OverlayView for T {}

/// Render overlays in bottom-to-top Z-order:
/// 1. Visible fullscreen overlays.
/// 2. Backdrop dim pass (once) when any modal overlay or extra modal layer is visible.
/// 3. Visible modal overlays in declared bottom-to-top order.
pub fn draw_overlays(
	f: &mut Frame,
	area: Rect,
	overlays: &[(OverlayKind, &dyn OverlayView)],
	has_extra_modal: bool,
) -> Result<()> {
	let mut any_modal = has_extra_modal;
	for &(kind, view) in overlays {
		if view.is_visible() {
			match kind {
				OverlayKind::Fullscreen => view.draw(f, area)?,
				OverlayKind::Modal => any_modal = true,
			}
		}
	}

	if any_modal {
		crate::ui::dim_buffer(f.buffer_mut(), area);
	}

	for &(kind, view) in overlays {
		if kind == OverlayKind::Modal && view.is_visible() {
			view.draw(f, area)?;
		}
	}

	Ok(())
}

/// Declare the single canonical overlay table for `App` in **bottom-to-top**
/// Z-order, generating:
/// - `overlays(&self)` in bottom-to-top draw order
/// - `components(&self)` and `components_mut(&mut self)` in **top-to-bottom**
///   event dispatch order (exact reverse of draw order), followed by `tabs`
/// - `any_popup_visible(&self)` and `any_fullscreen_popup_visible(&self)`
#[macro_export]
macro_rules! overlay_registry {
	(
		$self:ident,
		fullscreen: [$($fs:ident),+ $(,)?],
		modal: [$($modal:ident),+ $(,)?],
		tabs: [$($tab:ident),+ $(,)?]
	) => {
		fn draw_registered_overlays(
			&$self,
			f: &mut ratatui::Frame,
			area: ratatui::layout::Rect,
			has_extra_modal: bool,
		) -> anyhow::Result<()> {
			let overlays: [($crate::overlay::OverlayKind, &dyn $crate::overlay::OverlayView); _] = [
				$(($crate::overlay::OverlayKind::Fullscreen, &$self.$fs),)+
				$(($crate::overlay::OverlayKind::Modal, &$self.$modal),)+
			];
			$crate::overlay::draw_overlays(f, area, &overlays, has_extra_modal)
		}

		fn any_popup_visible(&$self) -> bool {
			$($self.$fs.is_visible() ||)+ $($self.$modal.is_visible())||+
		}

		fn any_fullscreen_popup_visible(&$self) -> bool {
			$($self.$fs.is_visible())||+
		}

		fn components(&$self) -> Vec<&dyn $crate::components::Component> {
			let mut list: Vec<&dyn $crate::components::Component> = vec![
				$(&$self.$fs,)+
				$(&$self.$modal,)+
			];
			// Top-most drawn overlay receives events & commands first.
			list.reverse();
			list.extend([$(&$self.$tab as &dyn $crate::components::Component),+]);
			list
		}

		fn components_mut(
			&mut $self,
		) -> Vec<&mut dyn $crate::components::Component> {
			let mut list: Vec<&mut dyn $crate::components::Component> = vec![
				$(&mut $self.$fs,)+
				$(&mut $self.$modal,)+
			];
			list.reverse();
			list.extend([$(&mut $self.$tab as &mut dyn $crate::components::Component),+]);
			list
		}
	};
}
