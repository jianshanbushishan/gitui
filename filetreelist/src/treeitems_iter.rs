use crate::{filetreeitems::FileTreeItems, item::FileTreeItem};

pub struct TreeItemsIterator<'a> {
	items: &'a [FileTreeItem],
	visible_slice: &'a [usize],
	pos: usize,
}

impl<'a> TreeItemsIterator<'a> {
	pub fn new(
		tree: &'a FileTreeItems,
		start_visual: usize,
		max_amount: usize,
	) -> Self {
		let visible = tree.visible_indices();
		let start = start_visual.min(visible.len());
		let end = start.saturating_add(max_amount).min(visible.len());
		Self {
			items: &tree.tree_items,
			visible_slice: &visible[start..end],
			pos: 0,
		}
	}
}

impl<'a> Iterator for TreeItemsIterator<'a> {
	type Item = (usize, &'a FileTreeItem);

	fn next(&mut self) -> Option<Self::Item> {
		let &abs_idx = self.visible_slice.get(self.pos)?;
		self.pos += 1;
		self.items.get(abs_idx).map(|item| (abs_idx, item))
	}
}
