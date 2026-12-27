use crate::{
	components::EventState,
	options::SharedOptions,
	ui::{self, style::SharedTheme},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
	buffer::Buffer,
	layout::{Constraint, Direction, Layout, Rect},
};
use std::cell::Cell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitSlot {
	Status,
	Log,
	Detail,
}

/// Reusable horizontal split-pane layout controller handling ratio persistence,
/// mouse-drag resizing, hover grip rendering, and single-pane zoom (`z`).
#[allow(clippy::struct_excessive_bools)]
pub struct SplitPane {
	slot: SplitSlot,
	total_area: Cell<Rect>,
	left_area: Cell<Rect>,
	right_area: Cell<Rect>,
	dragging: bool,
	hover: bool,
	zoomed: bool,
}

impl SplitPane {
	pub const fn new(slot: SplitSlot) -> Self {
		Self {
			slot,
			total_area: Cell::new(Rect::ZERO),
			left_area: Cell::new(Rect::ZERO),
			right_area: Cell::new(Rect::ZERO),
			dragging: false,
			hover: false,
			zoomed: false,
		}
	}

	pub const fn is_zoomed(&self) -> bool {
		self.zoomed
	}

	pub const fn set_zoomed(&mut self, zoomed: bool) {
		self.zoomed = zoomed;
	}

	pub const fn toggle_zoom(&mut self) -> bool {
		self.zoomed = !self.zoomed;
		self.zoomed
	}

	pub const fn reset_interaction(&mut self) {
		self.dragging = false;
		self.hover = false;
	}

	pub const fn left_area(&self) -> Rect {
		self.left_area.get()
	}

	pub const fn right_area(&self) -> Rect {
		self.right_area.get()
	}

	pub fn ratio(&self, options: &SharedOptions) -> u16 {
		let opts = options.borrow();
		match self.slot {
			SplitSlot::Status => opts.status_left_ratio(),
			SplitSlot::Log => opts.log_left_ratio(),
			SplitSlot::Detail => opts.detail_left_ratio(),
		}
	}

	fn set_preview_ratio(&self, options: &SharedOptions, ratio: u16) {
		let mut opts = options.borrow_mut();
		match self.slot {
			SplitSlot::Status => {
				opts.set_status_left_ratio_preview(ratio);
			}
			SplitSlot::Log => {
				opts.set_log_left_ratio_preview(ratio);
			}
			SplitSlot::Detail => {
				opts.set_detail_left_ratio_preview(ratio);
			}
		}
	}

	/// Split `rect` into `(left, right)` and cache areas for mouse hit-testing.
	///
	/// - When `!right_visible`, `left` occupies all of `rect` and `right` is empty.
	/// - When `right_visible && right_zoomed`, `left` is empty and `right` occupies all of `rect`.
	/// - Otherwise, splits horizontally using the persisted ratio for `self.slot`.
	pub fn split(
		&self,
		rect: Rect,
		options: &SharedOptions,
		right_visible: bool,
		right_zoomed: bool,
	) -> (Rect, Rect) {
		self.total_area.set(rect);
		if !right_visible {
			self.left_area.set(rect);
			self.right_area.set(Rect::default());
			return (rect, Rect::default());
		}
		if right_zoomed {
			self.left_area.set(Rect::default());
			self.right_area.set(rect);
			return (Rect::default(), rect);
		}
		let left_ratio = self.ratio(options);
		let right_ratio = 100_u16.saturating_sub(left_ratio);
		let chunks = Layout::default()
			.direction(Direction::Horizontal)
			.constraints([
				Constraint::Percentage(left_ratio),
				Constraint::Percentage(right_ratio),
			])
			.split(rect);
		self.left_area.set(chunks[0]);
		self.right_area.set(chunks[1]);
		(chunks[0], chunks[1])
	}

	/// Draw the vertical drag handle when hovering or dragging (and split is visible).
	pub fn draw_handle(
		&self,
		buf: &mut Buffer,
		options: &SharedOptions,
		theme: &SharedTheme,
		split_visible: bool,
	) {
		if split_visible
			&& (options.borrow().mouse_support()
				|| self.dragging
				|| self.hover)
		{
			let total = self.total_area.get();
			let right = self.right_area.get();
			theme.with(|t| {
				ui::draw_split_handle(
					buf,
					right.x,
					total.y,
					total.height,
					self.dragging || self.hover,
					t,
				);
			});
		}
	}

	/// Handle split-divider mouse press, drag, hover, and release.
	/// Returns `Consumed` on `Moved` ONLY when the hover highlight flips,
	/// avoiding unnecessary redraws on idle mouse movement.
	pub fn handle_mouse(
		&mut self,
		mouse: MouseEvent,
		options: &SharedOptions,
		split_visible: bool,
	) -> EventState {
		let total = self.total_area.get();
		let right = self.right_area.get();
		let split_x = right.x;
		let on_divider = split_visible
			&& total.width >= 20
			&& split_x > total.x
			&& mouse.row >= total.y
			&& mouse.row < total.bottom()
			&& mouse.column.abs_diff(split_x) <= 1;

		match mouse.kind {
			MouseEventKind::Down(MouseButton::Left) if on_divider => {
				self.dragging = true;
				self.hover = true;
				EventState::Consumed
			}
			MouseEventKind::Drag(MouseButton::Left)
				if self.dragging && total.width > 0 =>
			{
				let rel = mouse.column.saturating_sub(total.x);
				let pct = u16::try_from(
					(u32::from(rel) * 100) / u32::from(total.width),
				)
				.unwrap_or(50);
				self.set_preview_ratio(options, pct);
				EventState::Consumed
			}
			MouseEventKind::Moved => {
				if on_divider == self.hover {
					EventState::NotConsumed
				} else {
					self.hover = on_divider;
					EventState::Consumed
				}
			}
			MouseEventKind::Up(MouseButton::Left)
				if self.dragging =>
			{
				self.dragging = false;
				options.borrow_mut().save_preferences_now();
				EventState::Consumed
			}
			_ => EventState::NotConsumed,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::options::Options;
	use crossterm::event::KeyModifiers;
	use std::{cell::RefCell, rc::Rc};

	#[test]
	fn split_pane_hover_only_consumes_on_state_change() {
		let options = Rc::new(RefCell::new(Options::test_env()));
		let mut pane = SplitPane::new(SplitSlot::Status);
		let rect = Rect::new(0, 0, 100, 30);
		let (_left, right) = pane.split(rect, &options, true, false);
		assert_eq!(right.x, 50);

		let off_divider = MouseEvent {
			kind: MouseEventKind::Moved,
			column: 10,
			row: 5,
			modifiers: KeyModifiers::NONE,
		};
		assert!(!pane
			.handle_mouse(off_divider, &options, true)
			.is_consumed());

		let on_divider = MouseEvent {
			kind: MouseEventKind::Moved,
			column: 50,
			row: 5,
			modifiers: KeyModifiers::NONE,
		};
		// First enter consumes (triggers redraw to show grip).
		assert!(pane
			.handle_mouse(on_divider, &options, true)
			.is_consumed());
		// Subsequent move still on divider does not trigger redraw.
		assert!(!pane
			.handle_mouse(on_divider, &options, true)
			.is_consumed());
		// Leaving divider consumes (triggers redraw to hide grip).
		assert!(pane
			.handle_mouse(off_divider, &options, true)
			.is_consumed());
	}

	#[test]
	fn split_pane_drag_updates_and_persists_ratio() {
		let options = Rc::new(RefCell::new(Options::test_env()));
		let mut pane = SplitPane::new(SplitSlot::Log);
		let rect = Rect::new(0, 0, 100, 30);
		let (_left, right) = pane.split(rect, &options, true, false);
		assert_eq!(right.x, 60);

		assert!(pane
			.handle_mouse(
				MouseEvent {
					kind: MouseEventKind::Down(MouseButton::Left),
					column: 60,
					row: 10,
					modifiers: KeyModifiers::NONE,
				},
				&options,
				true,
			)
			.is_consumed());
		assert!(pane
			.handle_mouse(
				MouseEvent {
					kind: MouseEventKind::Drag(MouseButton::Left),
					column: 40,
					row: 10,
					modifiers: KeyModifiers::NONE,
				},
				&options,
				true,
			)
			.is_consumed());
		assert_eq!(options.borrow().log_left_ratio(), 40);

		assert!(pane
			.handle_mouse(
				MouseEvent {
					kind: MouseEventKind::Up(MouseButton::Left),
					column: 40,
					row: 10,
					modifiers: KeyModifiers::NONE,
				},
				&options,
				true,
			)
			.is_consumed());
		assert_eq!(options.borrow().log_left_ratio(), 40);
	}
}
