use crossterm::event::MouseEvent;
use std::time::{Duration, Instant};

/// Tracks pairs of left button presses in the same terminal cell.
#[derive(Default)]
pub struct DoubleClick {
	last: Option<(u16, u16, Instant)>,
}

impl DoubleClick {
	pub fn click(&mut self, mouse: MouseEvent) -> bool {
		let now = Instant::now();
		if self.last.take().is_some_and(|(x, y, time)| {
			(x, y) == (mouse.column, mouse.row)
				&& now.duration_since(time)
					<= Duration::from_millis(400)
		}) {
			return true;
		}
		self.last = Some((mouse.column, mouse.row, now));
		false
	}

	pub const fn reset(&mut self) {
		self.last = None;
	}
}

#[cfg(test)]
use crossterm::event::MouseEventKind;

#[cfg(test)]
pub fn mouse_event(
	kind: MouseEventKind,
	column: u16,
	row: u16,
) -> crossterm::event::Event {
	crossterm::event::Event::Mouse(MouseEvent {
		kind,
		column,
		row,
		modifiers: crossterm::event::KeyModifiers::NONE,
	})
}
