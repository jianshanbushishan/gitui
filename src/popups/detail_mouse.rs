use crate::{
	components::EventState, options::SharedOptions, ui::SplitPane,
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

/// Common routing for the full-screen commit, comparison and history views.
pub(super) enum DetailMouse {
	Done(EventState),
	Left,
	Preview,
	ScrollPreview(bool),
	Back,
}

impl DetailMouse {
	pub(super) fn route(
		split: &mut SplitPane,
		options: &SharedOptions,
		mouse: MouseEvent,
		zoomed: bool,
	) -> Self {
		let right = split.right_area();
		if split
			.handle_mouse(
				mouse,
				options,
				!zoomed && !right.is_empty(),
			)
			.is_consumed()
		{
			return Self::Done(EventState::Consumed);
		}
		let pos = Position::new(mouse.column, mouse.row);
		if !right.contains(pos)
			&& (zoomed || !split.left_area().contains(pos))
		{
			return Self::Done(EventState::NotConsumed);
		}
		match mouse.kind {
			MouseEventKind::Down(MouseButton::Right) => Self::Back,
			MouseEventKind::Down(MouseButton::Left)
				if right.contains(pos) =>
			{
				Self::Preview
			}
			MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
				if right.contains(pos) =>
			{
				Self::ScrollPreview(
					mouse.kind == MouseEventKind::ScrollDown,
				)
			}
			MouseEventKind::Down(MouseButton::Left)
			| MouseEventKind::ScrollUp
			| MouseEventKind::ScrollDown => Self::Left,
			_ => Self::Done(EventState::NotConsumed),
		}
	}
}
