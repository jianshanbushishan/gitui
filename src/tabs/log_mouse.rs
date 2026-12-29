use crate::{
	components::{
		CommitDetailsComponent, CommitList, Component, EventState,
	},
	options::SharedOptions,
	ui::SplitPane,
};
use anyhow::Result;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

pub(super) enum LogMouse {
	Done(EventState),
	SelectionChanged,
	Inspect(Option<String>),
}

impl LogMouse {
	/// Logs and stashes use the same commit list and inline details layout.
	pub(super) fn route(
		mouse: MouseEvent,
		split: &mut SplitPane,
		options: &SharedOptions,
		list: &mut CommitList,
		details: &mut CommitDetailsComponent,
	) -> Result<Self> {
		let split_visible =
			details.is_visible() && !split.is_zoomed();
		if split
			.handle_mouse(mouse, options, split_visible)
			.is_consumed()
		{
			return Ok(Self::Done(EventState::Consumed));
		}
		let pos = (mouse.column, mouse.row).into();
		if matches!(
			mouse.kind,
			MouseEventKind::Down(MouseButton::Right)
		) && details.is_visible()
			&& split.right_area().contains(pos)
		{
			if split.is_zoomed() {
				split.set_zoomed(false);
			} else {
				details.hide();
			}
			return Ok(Self::Done(EventState::Consumed));
		}
		let click = match mouse.kind {
			MouseEventKind::Down(MouseButton::Left) => true,
			MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
				false
			}
			_ => return Ok(Self::Done(EventState::NotConsumed)),
		};
		if details.is_visible() && split.right_area().contains(pos) {
			if details.handle_mouse(mouse) {
				return Ok(Self::Inspect(
					details
						.files()
						.selection_file()
						.map(|file| file.path),
				));
			}
		} else if split.left_area().contains(pos) {
			if click {
				if details.is_visible() {
					details.focus_details();
				}
				let previous =
					list.selected_entry().map(|entry| entry.id);
				if list.click(mouse) {
					return Ok(Self::Inspect(None));
				}
				if list.selected_entry().map(|entry| entry.id)
					!= previous
				{
					return Ok(Self::SelectionChanged);
				}
			} else if list.scroll_mouse(
				mouse.kind == MouseEventKind::ScrollDown,
			)? {
				return Ok(Self::SelectionChanged);
			}
		} else {
			return Ok(Self::Done(EventState::NotConsumed));
		}
		Ok(Self::Done(EventState::Consumed))
	}
}
