use crate::{
	i18n::tr,
	ui::{self, style::SharedTheme},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
	layout::{Position, Rect},
	text::{Line, Span},
	widgets::Block,
	Frame,
};

#[derive(Clone, Copy)]
pub(super) struct ChoiceLayout {
	area: Rect,
	rows: Rect,
	offset: usize,
	selected: usize,
	count: usize,
	confirm: Rect,
	cancel: Rect,
}

pub(super) enum ChoiceEvent {
	Select(usize),
	Confirm,
	Cancel,
}

pub(super) fn mode_line(
	theme: &SharedTheme,
	selected: bool,
	(name, description): (&'static str, &'static str),
) -> Line<'static> {
	let marker = if selected { "> " } else { "  " };
	Line::from(vec![
		Span::styled(marker, theme.text(true, selected)),
		Span::styled(name, theme.text(true, selected)),
		Span::styled(description, theme.text(true, false)),
	])
}

impl ChoiceLayout {
	/// Only rendered choices and fully visible buttons are clickable.
	pub(super) fn draw(
		f: &mut Frame,
		area: Rect,
		block: Block<'_>,
		lines: &[Line<'_>],
		header: usize,
		selected: usize,
		buttons: Option<(&SharedTheme, Span<'_>)>,
	) -> Self {
		let inner = block.inner(area);
		let height = usize::from(inner.height);
		let top =
			ui::calc_scroll_top(0, height.max(1), header + selected);
		let start = header.saturating_sub(top);
		let end = lines.len().saturating_sub(top).min(height);
		let mut layout = Self {
			area,
			rows: Rect::new(
				inner.x,
				inner.y.saturating_add(
					u16::try_from(start).unwrap_or_default(),
				),
				inner.width,
				u16::try_from(end.saturating_sub(start))
					.unwrap_or_default(),
			),
			offset: top.saturating_sub(header),
			selected,
			count: lines.len().saturating_sub(header),
			confirm: Rect::default(),
			cancel: Rect::default(),
		};
		ui::render_block_text(
			f.buffer_mut(),
			area,
			block,
			lines.iter().skip(top),
		);

		if let Some((theme, confirm)) = buttons {
			let cancel = Span::styled(
				tr("[ Cancel ]", "[ 取消 ]"),
				theme.commandbar_key(),
			);
			let width = confirm.width() + 2 + cancel.width();
			if height > lines.len()
				&& width <= usize::from(inner.width)
			{
				let y = inner.bottom() - 1;
				let x = inner.left();
				let confirm_width = u16::try_from(confirm.width())
					.unwrap_or_default();
				let cancel_width =
					u16::try_from(cancel.width()).unwrap_or_default();
				layout.cancel = Rect::new(x, y, cancel_width, 1);
				layout.confirm = Rect::new(
					x + cancel_width + 2,
					y,
					confirm_width,
					1,
				);
				f.render_widget(confirm, layout.confirm);
				f.render_widget(cancel, layout.cancel);
			}
		}
		layout
	}

	pub(super) fn hit(
		self,
		mouse: MouseEvent,
		selected: usize,
	) -> Option<ChoiceEvent> {
		let pos = Position::new(mouse.column, mouse.row);
		match mouse.kind {
			MouseEventKind::Down(MouseButton::Right) => Some(ChoiceEvent::Cancel),
			MouseEventKind::Down(MouseButton::Left) => {
				if !self.area.contains(pos)
					|| self.cancel.contains(pos)
				{
					Some(ChoiceEvent::Cancel)
				} else if self.confirm.contains(pos)
					&& self.selected == selected
				{
					Some(ChoiceEvent::Confirm)
				} else if self.rows.contains(pos) {
					Some(ChoiceEvent::Select(
						self.offset
							+ usize::from(mouse.row - self.rows.y),
					))
				} else {
					None
				}
			}
			MouseEventKind::ScrollUp if self.rows.contains(pos) => {
				Some(ChoiceEvent::Select(selected.saturating_sub(1)))
			}
			MouseEventKind::ScrollDown if self.rows.contains(pos) => {
				Some(ChoiceEvent::Select(
					(selected + 1).min(self.count.saturating_sub(1)),
				))
			}
			_ => None,
		}
	}
}
