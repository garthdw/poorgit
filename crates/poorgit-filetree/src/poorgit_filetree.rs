use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::RangeInclusive;

use poorgit_git::bstr::{BStr, BString, ByteSlice};
use poorgit_git::{DiffSide, File};
use poorgit_search::Filter;

/// lazygit's `gui.fileTreeSortOrder`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    #[default]
    Mixed,
    FilesFirst,
    FoldersFirst,
}

/// How the files are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    #[default]
    Tree,
    /// A list of whole paths.
    Flat,
    /// A flat list in the order of `FileTree::set_order`, once that is known.
    Ordered,
}

impl Layout {
    /// lazygit's switch between a tree and a flat list.
    pub fn toggled(self) -> Self {
        match self {
            Layout::Tree => Layout::Flat,
            Layout::Flat | Layout::Ordered => Layout::Tree,
        }
    }
}

/// lazygit's file tree settings, with its defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// `gui.showFileTree`: a tree rather than a flat list.
    pub layout: Layout,
    /// `gui.showRootItemInFileTree`: a `.` directory above everything.
    pub show_root_item: bool,
    /// `gui.fileTreeSortOrder`.
    pub sort_order: SortOrder,
    /// `gui.fileTreeSortCaseSensitive`.
    pub sort_case_sensitive: bool,
    /// Whether a flat list has files with conflicts first and untracked ones last, as is of use
    /// only for uncommitted changes: a commit's added files would be last.
    pub groups_by_state: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            layout: Layout::Tree,
            show_root_item: true,
            sort_order: SortOrder::Mixed,
            sort_case_sensitive: true,
            groups_by_state: true,
        }
    }
}

/// Which files to show, as lazygit's display filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    /// Those with staged changes.
    Staged,
    /// Those with unstaged changes, untracked files included.
    Unstaged,
    /// Those that are committed or staged.
    Tracked,
    Untracked,
    /// Those with conflicts, and those that had them since they are all that is shown, so that
    /// their diffs can be checked.
    Conflicted,
}

/// A file, or a directory of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// Prefixed with `./` under the root item, so that the root item has a path of its own.
    internal_path: BString,
    /// `None` for a directory.
    pub file: Option<File>,
    /// The untracked file at the path of a `file` staged as deleted.
    replacement: Option<File>,
    pub children: Vec<Node>,
    /// How many directories with a single directory in them are squashed into this one, so that
    /// `a/b/` takes one row rather than two.
    pub compression_level: usize,
}

impl Node {
    fn directory(internal_path: BString) -> Self {
        Self {
            internal_path,
            file: None,
            replacement: None,
            children: Vec::new(),
            compression_level: 0,
        }
    }

    pub fn is_file(&self) -> bool {
        self.file.is_some()
    }

    /// The path from the repository's root, for display and git commands.
    pub fn path(&self) -> &BStr {
        without_root_item(self.internal_path.as_bstr())
    }

    /// The paths of the directories this node stands for: its own, then those squashed into it.
    /// The root item's is `.`.
    pub fn paths(&self) -> Vec<&BStr> {
        let mut path = self.internal_path.as_bstr();
        let mut paths = vec![without_root_item(path)];
        for _ in 0..self.compression_level {
            let Some(slash) = path.rfind_byte(b'/') else {
                break;
            };
            path = path[..slash].as_bstr();
            paths.push(without_root_item(path));
        }
        paths
    }

    fn sort(&mut self, cmp: &impl Fn(&Node, &Node) -> Ordering) {
        self.children.sort_by(cmp);
        for child in &mut self.children {
            child.sort(cmp);
        }
    }

    fn compress(&mut self) {
        for child in &mut self.children {
            while let [grandchild] = child.children.as_mut_slice()
                && !grandchild.is_file()
            {
                let compression_level = child.compression_level + 1;
                *child = std::mem::replace(grandchild, Node::directory(BString::default()));
                child.compression_level = compression_level;
            }
            child.compress();
        }
    }

    /// The files in this node: those at its path if it is one, or those under it.
    pub fn files(&self) -> Box<dyn Iterator<Item = &File> + '_> {
        match &self.file {
            Some(_) => Box::new(self.files_at_path()),
            None => Box::new(self.children.iter().flat_map(Node::files_within)),
        }
    }

    /// A deleted file has others under it where a directory has taken its place.
    fn files_within(&self) -> Box<dyn Iterator<Item = &File> + '_> {
        let under = self.children.iter().flat_map(Node::files_within);
        Box::new(self.files_at_path().chain(under))
    }

    fn files_at_path(&self) -> impl Iterator<Item = &File> {
        self.file.iter().chain(&self.replacement)
    }

    /// The side of the working tree's diff that this node's unstaged changes are on.
    pub fn unstaged_side(&self) -> DiffSide {
        if self.is_file() && self.files().any(File::is_untracked) {
            DiffSide::Untracked
        } else {
            DiffSide::Unstaged
        }
    }

    fn find(&self, path: &BStr) -> Option<&Node> {
        self.children.iter().find_map(|child| {
            if child.path() == path {
                Some(child)
            } else {
                child.find(path)
            }
        })
    }

    fn into_leaves(self, leaves: &mut Vec<Node>) {
        if self.is_file() {
            leaves.push(self);
        } else {
            for child in self.children {
                child.into_leaves(leaves);
            }
        }
    }

    fn push_rows<'a>(
        &'a self,
        depth: usize,
        directory_segments: usize,
        collapsed: &HashSet<BString>,
        rows: &mut Vec<Row<'a>>,
    ) {
        rows.push(Row {
            node: self,
            depth,
            directory_segments,
        });
        let children = self.shown_children(collapsed);
        if !children.is_empty() {
            let directory_segments = segments(self.internal_path.as_bstr()).len();
            for child in children {
                child.push_rows(depth + 1, directory_segments, collapsed, rows);
            }
        }
    }

    /// How many rows `push_rows` adds.
    fn row_count(&self, collapsed: &HashSet<BString>) -> usize {
        let children = self.shown_children(collapsed).iter();
        1 + children
            .map(|child| child.row_count(collapsed))
            .sum::<usize>()
    }

    fn shown_children(&self, collapsed: &HashSet<BString>) -> &[Node] {
        if self.children.is_empty() || collapsed.contains(&self.internal_path) {
            &[]
        } else {
            &self.children
        }
    }

    /// The node's path less the first `directory_segments` segments, its directory's, as
    /// lazygit's `fileNameAtDepth` has it.
    fn name(&self, directory_segments: usize) -> BString {
        let parts = segments(self.internal_path.as_bstr());
        let mut skip = directory_segments;
        if skip == 0 && parts.first() == Some(&b".".as_bstr()) {
            if parts.len() == 1 {
                return "/".into();
            }
            skip = 1;
        }
        let name = join(parts.get(skip..).unwrap_or_default());
        let Some(previous_path) = self
            .file
            .as_ref()
            .and_then(|file| file.previous_path.as_ref())
        else {
            return name;
        };
        let show_root_item = self.internal_path.starts_with(b"./");
        let previous_internal_path = internal_path(previous_path.as_bstr(), show_root_item);
        let previous_parts = segments(previous_internal_path.as_bstr());
        // Renamed within its directory, the previous path loses that directory too.
        let same_directory =
            previous_parts.len() == parts.len() && previous_parts.get(..skip) == parts.get(..skip);
        let previous_name = if same_directory {
            join(previous_parts.get(skip..).unwrap_or_default())
        } else {
            previous_path.clone()
        };
        [previous_name.as_slice(), " → ".as_bytes(), name.as_slice()]
            .concat()
            .into()
    }
}

/// A row of the files panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row<'a> {
    pub node: &'a Node,
    /// How far to indent the row. A compressed directory counts once.
    pub depth: usize,
    directory_segments: usize,
}

impl Row<'_> {
    /// What the row shows: its path less its directory's, or `old → new` for a rename. Made only
    /// for the rows drawn, as there can be many thousands.
    pub fn name(&self) -> BString {
        self.node.name(self.directory_segments)
    }
}

/// The files panel's tree of changed files, with its collapsed directories.
#[derive(Debug)]
pub struct FileTree {
    options: Options,
    files: Vec<File>,
    status_filter: Option<StatusFilter>,
    /// The paths of those that `StatusFilter::Conflicted` shows.
    conflicted: HashSet<BString>,
    /// What the paths of the files shown match.
    filter: Option<Filter>,
    /// The place of each file in `Layout::Ordered`.
    ranks: HashMap<BString, usize>,
    root: Node,
    /// Changed through `change_collapsed`, which keeps `row_count` up to date.
    collapsed: HashSet<BString>,
    /// How many `rows` there are, which laying out the panels asks for several times a frame.
    row_count: usize,
}

impl AsRef<FileTree> for FileTree {
    fn as_ref(&self) -> &FileTree {
        self
    }
}

impl AsMut<FileTree> for FileTree {
    fn as_mut(&mut self) -> &mut FileTree {
        self
    }
}

impl FileTree {
    pub fn new(options: Options) -> Self {
        Self {
            options,
            files: Vec::new(),
            status_filter: None,
            conflicted: HashSet::new(),
            filter: None,
            ranks: HashMap::new(),
            root: Node::directory(BString::default()),
            collapsed: HashSet::new(),
            row_count: 0,
        }
    }

    /// Shows only the files that `filter` takes, or all of them.
    pub fn set_status_filter(&mut self, filter: Option<StatusFilter>) {
        self.status_filter = filter;
        self.conflicted = conflicted(&self.files).collect();
        self.rebuild();
    }

    pub fn status_filter(&self) -> Option<StatusFilter> {
        self.status_filter
    }

    /// Shows only the files whose path matches `filter`, or all of them.
    pub fn set_filter(&mut self, filter: Option<Filter>) {
        self.filter = filter;
        self.rebuild();
    }

    pub fn filter(&self) -> Option<&Filter> {
        self.filter.as_ref()
    }

    /// Whether files may be hidden, so that what is done to a directory is done to its files
    /// shown.
    pub fn hides_files(&self) -> bool {
        self.status_filter.is_some() || self.filter.is_some()
    }

    /// Whether git tracks the file at `path`, or a changed one in the directory there, whether or
    /// not it is hidden.
    pub fn is_tracked(&self, path: &BStr) -> bool {
        let mut tracked = self.files.iter().filter(|file| !file.is_untracked());
        tracked.any(|file| file.path == path || is_in(file.path.as_ref(), path))
    }

    pub fn set_files(&mut self, files: Vec<File>) {
        // Most refreshes find the same files.
        if self.files != files {
            self.files = files;
            self.rebuild();
        }
    }

    /// Takes the files that a refresh of the working tree found. As in lazygit, those with
    /// conflicts are all that is shown from when some first have them until none do, unless another
    /// filter is set.
    pub fn refresh(&mut self, files: Vec<File>) {
        let had_conflicts = conflicted(&self.files).next().is_some();
        let has_conflicts = conflicted(&files).next().is_some();
        let filter = match self.status_filter {
            None if has_conflicts && !had_conflicts => Some(StatusFilter::Conflicted),
            Some(StatusFilter::Conflicted) if !has_conflicts => None,
            filter => filter,
        };
        if self.status_filter == filter {
            self.conflicted.extend(conflicted(&files));
            self.set_files(files);
        } else {
            self.files = files;
            self.set_status_filter(filter);
        }
    }

    fn passes_status_filter(&self, file: &File) -> bool {
        let is_tracked = file.is_tracked() || file.has_staged_changes();
        match self.status_filter {
            None => true,
            Some(StatusFilter::Staged) => file.has_staged_changes(),
            Some(StatusFilter::Unstaged) => file.has_unstaged_changes(),
            Some(StatusFilter::Tracked) => is_tracked,
            Some(StatusFilter::Untracked) => !is_tracked,
            Some(StatusFilter::Conflicted) => self.conflicted.contains(&file.path),
        }
    }

    /// Has `Layout::Ordered` show the files in the order of `paths`, and any others after them.
    /// Gives whether that is another order than before.
    pub fn set_order(&mut self, paths: Vec<BString>) -> bool {
        let ranks = (paths.into_iter().enumerate())
            .map(|(rank, path)| (path, rank))
            .collect();
        let is_new = self.ranks != ranks;
        if is_new {
            self.ranks = ranks;
            self.rebuild();
        }
        is_new
    }

    /// Every changed file, collapsed or hidden or not.
    pub fn files(&self) -> &[File] {
        &self.files
    }

    pub fn layout(&self) -> Layout {
        self.options.layout
    }

    pub fn set_layout(&mut self, layout: Layout) {
        self.options.layout = layout;
        self.rebuild();
    }

    /// Whether the files are in the order of `set_order`, rather than waiting for one.
    pub fn is_ordered(&self) -> bool {
        self.options.layout == Layout::Ordered && !self.ranks.is_empty()
    }

    fn rebuild(&mut self) {
        let mut files: Vec<&File> = (self.files.iter())
            .filter(|file| self.passes_status_filter(file))
            .collect();
        if let Some(filter) = &self.filter {
            let paths = files.iter().map(|file| file.path.to_string());
            files = filter
                .matches(paths)
                .into_iter()
                .filter_map(|index| files.get(index).copied())
                .collect();
        }
        self.root = if self.options.layout == Layout::Tree {
            build_tree(&files, &self.options)
        } else {
            build_flat_tree(&files, &self.options)
        };
        if self.is_ordered() {
            let rank = |file: &Node| self.ranks.get(file.path()).copied().unwrap_or(usize::MAX);
            self.root.children.sort_by_key(rank);
        }
        self.count_rows();
    }

    fn count_rows(&mut self) {
        let children = self.root.children.iter();
        self.row_count = children.map(|child| child.row_count(&self.collapsed)).sum();
    }

    fn change_collapsed(&mut self, change: impl FnOnce(&mut HashSet<BString>)) {
        change(&mut self.collapsed);
        self.count_rows();
    }

    /// The directory every file shown is in, whether or not it has a row.
    pub fn root(&self) -> &Node {
        &self.root
    }

    /// The node at `path`, in a collapsed directory or not.
    pub fn node_at(&self, path: &BStr) -> Option<&Node> {
        self.root.find(path)
    }

    /// The visible rows, top to bottom.
    pub fn rows(&self) -> Vec<Row<'_>> {
        let mut rows = Vec::new();
        for child in &self.root.children {
            child.push_rows(0, 0, &self.collapsed, &mut rows);
        }
        rows
    }

    /// How many `rows` there are, without listing them.
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    /// The nodes of `rows`, less those inside a directory among them, as lazygit's
    /// `normalisedSelectedNodes`.
    pub fn nodes(&self, rows: RangeInclusive<usize>) -> Vec<&Node> {
        let mut nodes = Vec::new();
        let mut directory_depth = None;
        let rows = self
            .rows()
            .into_iter()
            .take(rows.end() + 1)
            .skip(*rows.start());
        for row in rows {
            if directory_depth.is_some_and(|depth| row.depth > depth) {
                continue;
            }
            directory_depth = (!row.node.is_file()).then_some(row.depth);
            nodes.push(row.node);
        }
        nodes
    }

    /// The paths to limit a diff of `node` to, with both ends of each rename, as git only pairs
    /// them up if it is given both.
    pub fn diff_paths(&self, node: &Node) -> Vec<BString> {
        if let Some(file) = &node.file {
            return file.paths().map(ToOwned::to_owned).collect();
        }
        let directory = node.path();
        let touches = |file: &&File| file.paths().any(|path| is_in(path, directory));
        if self.hides_files() {
            let mut shown: Vec<&File> = self.root.files().filter(touches).collect();
            // Renames first, for both ends to be in one batch if there are too many paths for one
            // command.
            shown.sort_by_key(|file| file.previous_path.is_none());
            let paths = shown.into_iter().flat_map(File::paths);
            return paths.map(ToOwned::to_owned).collect();
        }
        // Whatever a directory outside this one has that isn't in the diff anyway, as lazygit's
        // `collapseToDirs`: another can stand in for the paths in it, which may be too many for a
        // command line.
        let has_more: HashSet<&BStr> = self
            .files
            .iter()
            .filter(|file| !touches(file))
            .flat_map(File::paths)
            .flat_map(parents)
            .collect();
        let mut paths: BTreeSet<&BStr> = self
            .files
            .iter()
            .filter(touches)
            .flat_map(File::paths)
            .filter(|path| !is_in(path, directory))
            .map(|path| {
                parents(path)
                    .take_while(|parent| !has_more.contains(parent))
                    .last()
                    .unwrap_or(path)
            })
            .collect();
        paths.insert(directory);
        paths
            .iter()
            .filter(|path| !parents(path).any(|parent| paths.contains(parent)))
            .map(|&path| path.to_owned())
            .collect()
    }

    /// Differs once the diff of what is at `path`, a file or a directory, may have changed. `None`
    /// if that can't be told.
    pub fn version(&self, path: &BStr) -> Option<u64> {
        let mut hasher = DefaultHasher::new();
        for file in &self.files {
            if file.paths().any(|own| own == path || is_in(own, path)) {
                file.stamp?;
                file.hash(&mut hasher);
            }
        }
        Some(hasher.finish())
    }

    pub fn is_collapsed(&self, node: &Node) -> bool {
        self.collapsed.contains(&node.internal_path)
    }

    /// Collapses the directory at `row`, or expands it.
    pub fn toggle_collapsed(&mut self, row: usize) {
        let rows = self.rows();
        let Some(node) = rows.get(row).map(|row| row.node) else {
            return;
        };
        if node.is_file() {
            return;
        }
        let path = node.internal_path.clone();
        self.change_collapsed(|collapsed| {
            if !collapsed.remove(&path) {
                collapsed.insert(path);
            }
        });
    }

    /// Collapses the directory shown at `path`, or expands it.
    pub fn toggle_collapsed_at(&mut self, path: &BStr) {
        let row = self.rows().iter().position(|row| row.node.path() == path);
        if let Some(row) = row {
            self.toggle_collapsed(row);
        }
    }

    /// Expands the directories that `row` is in. It may show while one is collapsed, as a chain of
    /// directories with nothing else in them is one row.
    pub fn expand_to(&mut self, row: usize) {
        let rows = self.rows();
        let Some(path) = rows.get(row).map(|row| row.node.internal_path.clone()) else {
            return;
        };
        self.expand_parents(path.as_bstr());
    }

    fn expand_parents(&mut self, internal_path: &BStr) {
        self.change_collapsed(|collapsed| {
            for directory in parents(internal_path) {
                collapsed.remove(directory);
            }
        });
    }

    /// Expands the directories that the file at `path` is in, and gives its row, if it is shown.
    pub fn reveal(&mut self, path: &BStr) -> Option<usize> {
        let internal_path = internal_path(path, self.options.show_root_item);
        self.expand_parents(internal_path.as_bstr());
        self.rows()
            .iter()
            .position(|row| row.node.is_file() && row.node.path() == path)
    }

    pub fn collapse_all(&mut self) {
        let directories: Vec<_> = self
            .rows()
            .iter()
            .filter(|row| !row.node.is_file())
            .map(|row| row.node.internal_path.clone())
            .collect();
        self.change_collapsed(|collapsed| collapsed.extend(directories));
    }

    pub fn expand_all(&mut self) {
        self.change_collapsed(HashSet::clear);
    }
}

fn build_tree(files: &[&File], options: &Options) -> Node {
    let mut files: Vec<_> = files
        .iter()
        .map(|&file| {
            (
                internal_path(file.path.as_bstr(), options.show_root_item),
                file,
            )
        })
        .collect();
    // Sorted, a directory's contents are contiguous, so a path's directories are each the last
    // child added. A stable sort keeps the order of the two entries git reports for one path (staged
    // as deleted, then untracked), of which lazygit shows the first.
    files.sort_by(|(a, _), (b, _)| a.cmp(b));
    let only_file = files.len() == 1;

    let mut root = Node::directory(BString::default());
    for (path, file) in files {
        let segments: Vec<_> = path.split_str("/").collect();
        let mut current = &mut root;
        for index in 0..segments.len() {
            let is_file = index == segments.len() - 1;
            let prefix = BString::from(segments[..=index].join(&b'/'));
            // A lone file at the top needs no root item above it.
            if index == 0 && only_file && segments.len() == 2 {
                continue;
            }
            let exists = current
                .children
                .last()
                .is_some_and(|child| child.internal_path == prefix);
            if !exists {
                let mut child = Node::directory(prefix);
                if is_file {
                    child.file = Some(file.clone());
                }
                current.children.push(child);
            }
            let Some(child) = current.children.last_mut() else {
                break;
            };
            if exists && is_file {
                child.replacement = Some(file.clone());
            }
            current = child;
        }
    }

    root.sort(&comparator(options));
    root.compress();
    root
}

/// The tree's files without their directories.
fn build_flat_tree(files: &[&File], options: &Options) -> Node {
    let mut leaves = Vec::new();
    build_tree(files, options).into_leaves(&mut leaves);
    if options.groups_by_state {
        leaves.sort_by_key(|leaf| {
            let file = leaf.file.as_ref();
            (
                !file.is_some_and(File::has_merge_conflicts),
                !file.is_some_and(File::is_tracked),
            )
        });
    }
    Node {
        children: leaves,
        ..Node::directory(BString::default())
    }
}

/// The directories `path` is in, the innermost first, less the repository's root.
pub fn parents(path: &BStr) -> impl Iterator<Item = &BStr> {
    path.rfind_iter("/").map(|slash| path[..slash].as_bstr())
}

fn is_in(path: &BStr, directory: &BStr) -> bool {
    directory == "." || parents(path).any(|parent| parent == directory)
}

fn internal_path(path: &BStr, show_root_item: bool) -> BString {
    if show_root_item {
        [b"./".as_slice(), path.as_bytes()].concat().into()
    } else {
        path.to_owned()
    }
}

fn segments(path: &BStr) -> Vec<&BStr> {
    path.split_str("/").map(ByteSlice::as_bstr).collect()
}

fn join(segments: &[&BStr]) -> BString {
    let segments: Vec<&[u8]> = segments.iter().map(|segment| segment.as_bytes()).collect();
    BString::from(segments.join(&b'/'))
}

fn without_root_item(internal_path: &BStr) -> &BStr {
    internal_path
        .strip_prefix(b"./")
        .map_or(internal_path, ByteSlice::as_bstr)
}

fn comparator(options: &Options) -> impl Fn(&Node, &Node) -> Ordering {
    let case_sensitive = options.sort_case_sensitive;
    let directories = match options.sort_order {
        SortOrder::Mixed => None,
        SortOrder::FoldersFirst => Some(Ordering::Less),
        SortOrder::FilesFirst => Some(Ordering::Greater),
    };
    move |a, b| {
        if let Some(directories) = directories
            && a.is_file() != b.is_file()
        {
            return if a.is_file() {
                directories.reverse()
            } else {
                directories
            };
        }
        if case_sensitive {
            a.internal_path.cmp(&b.internal_path)
        } else {
            a.internal_path
                .to_lowercase()
                .cmp(&b.internal_path.to_lowercase())
        }
    }
}

fn conflicted(files: &[File]) -> impl Iterator<Item = BString> {
    let files = files.iter().filter(|file| file.has_merge_conflicts());
    files.map(|file| file.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn shows_only_the_files_with_the_status_asked_for() {
        let mut tree = FileTree::new(without_root_item());
        tree.set_files(vec![
            file(b"M ", "staged"),
            file(b" M", "unstaged"),
            file(b"AM", "new-both"),
            file(b"A ", "new-staged"),
            file(b"??", "untracked"),
        ]);
        for (filter, shown) in [
            (
                StatusFilter::Staged,
                &["new-both", "new-staged", "staged"][..],
            ),
            (
                StatusFilter::Unstaged,
                &["new-both", "unstaged", "untracked"],
            ),
            (
                StatusFilter::Tracked,
                &["new-both", "new-staged", "staged", "unstaged"],
            ),
            (StatusFilter::Untracked, &["untracked"]),
        ] {
            tree.set_status_filter(Some(filter));
            assert_eq!(render(&tree), shown, "{filter:?}");
        }
        tree.refresh(vec![file(b"M ", "staged"), file(b"UU", "conflicted")]);
        assert_eq!(render(&tree), [""; 0], "conflicts leave a chosen filter");
        tree.set_status_filter(None);
        tree.refresh(vec![file(b"M ", "staged"), file(b"UU", "conflicted")]);
        assert_eq!(render(&tree).len(), 2, "all of them, as chosen");
    }

    #[test]
    fn rebuilds_the_root_as_a_filter_is_set_and_cleared() {
        let mut tree = FileTree::new(Options::default());
        tree.set_files(vec![file(b"UU", "a/x"), file(b"M ", "b")]);
        tree.set_status_filter(Some(StatusFilter::Conflicted));
        let paths: Vec<String> = tree
            .rows()
            .iter()
            .map(|row| row.node.path().to_string())
            .collect();
        assert_eq!(paths, ["a", "a/x"]);
        assert_eq!(tree.files().len(), 2, "files() has them all");
        tree.set_status_filter(None);
        let paths: Vec<String> = tree
            .rows()
            .iter()
            .map(|row| row.node.path().to_string())
            .collect();
        assert_eq!(
            paths,
            [".", "a", "a/x", "b"],
            "with the root, for two at the top"
        );
    }

    #[test]
    fn shows_only_conflicted_files_until_all_are_resolved() {
        let mut tree = FileTree::new(without_root_item());
        tree.refresh(vec![file(b" M", "a"), file(b" M", "b")]);
        assert_eq!(render(&tree), ["a", "b"]);
        tree.refresh(vec![file(b" M", "a"), file(b"UU", "b"), file(b"UU", "c")]);
        assert_eq!(render(&tree), ["b", "c"]);
        tree.refresh(vec![file(b" M", "a"), file(b"M ", "b"), file(b"UU", "c")]);
        assert_eq!(render(&tree), ["b", "c"], "with the one resolved since");
        tree.refresh(vec![file(b" M", "a"), file(b"M ", "b"), file(b"M ", "c")]);
        assert_eq!(render(&tree), ["a", "b", "c"]);
    }

    #[test]
    fn finds_and_collapses_nodes_by_path() {
        let mut tree = tree(without_root_item(), &["dir/a", "dir/b", "c"]);
        tree.toggle_collapsed_at(b"dir".as_bstr());
        assert_eq!(render(&tree), ["c", "dir/"]);
        let paths = |path: &str| -> Vec<String> {
            let node = tree.node_at(path.into());
            let files = node.into_iter().flat_map(Node::files);
            files.map(|file| file.path.to_string()).collect()
        };
        assert_eq!(paths("dir"), ["dir/a", "dir/b"]);
        assert_eq!(paths("dir/a"), ["dir/a"], "though it is collapsed");
        assert!(paths("gone").is_empty());
        tree.toggle_collapsed_at(b"dir".as_bstr());
        assert_eq!(render(&tree).len(), 4);
    }

    #[test]
    fn diffs_an_untracked_file_that_replaces_a_deleted_one_as_untracked() {
        let mut tree = FileTree::new(without_root_item());
        tree.set_files(vec![
            file(b" D", "a"),
            file(b"??", "a"),
            file(b"??", "dir/b"),
        ]);
        let side = |path: &str| tree.node_at(path.into()).map(Node::unstaged_side);
        assert_eq!(side("a"), Some(DiffSide::Untracked));
        assert_eq!(side("dir"), Some(DiffSide::Unstaged));
    }

    #[test]
    fn shows_only_the_files_that_match_the_filter() {
        let mut tree = tree(Options::default(), &["a/x", "a/y", "b/X", "c"]);
        tree.set_filter(Some(Filter {
            text: "x".into(),
            fuzzy: false,
        }));
        assert_eq!(
            render(&tree),
            ["./", "  ./a/", "    ./a/x", "  ./b/", "    ./b/X"]
        );
        tree.set_files(vec![file(b" M", "a/xy"), file(b" M", "a/y")]);
        assert_eq!(
            render(&tree),
            ["./a/", "  ./a/xy"],
            "of those read since too"
        );
        tree.set_filter(None);
        assert_eq!(render(&tree), ["./a/", "  ./a/xy", "  ./a/y"]);
    }

    #[test]
    fn has_another_version_once_what_is_at_a_path_changes() {
        let stamped = |path: &str, stamp| File {
            stamp,
            ..file(b" M", path)
        };
        let version = |files: &[File], path: &str| {
            let mut tree = FileTree::new(Options::default());
            tree.set_files(files.to_vec());
            tree.version(path.into())
        };
        let before = [stamped("dir/a", Some(1)), stamped("b", Some(1))];
        let after = [stamped("dir/a", Some(2)), stamped("b", Some(1))];
        for path in ["dir/a", "dir", "."] {
            assert!(version(&before, path).is_some());
            assert_ne!(version(&before, path), version(&after, path), "{path}");
        }
        assert_eq!(version(&before, "b"), version(&after, "b"));
        assert_ne!(version(&before, "dir"), version(&before[1..], "dir"));

        let moved_out = File {
            previous_path: Some("dir/a".into()),
            ..stamped("a", Some(1))
        };
        assert_ne!(version(&[moved_out], "dir"), version(&[], "dir"));

        let unknown = [stamped("dir/a", None), stamped("b", Some(1))];
        assert_eq!(version(&unknown, "dir"), None);
        assert_eq!(version(&unknown, "b"), version(&before, "b"));
    }

    /// lazygit's `TestDiffPathsForNode`.
    #[test]
    fn limits_a_diff_to_whole_renames() {
        let renamed = |path: &str, from: &str| File {
            previous_path: Some(from.into()),
            ..file(b"R ", path)
        };
        let diff_paths =
            |files: &[File], path: &str, filter: Option<StatusFilter>| -> Vec<String> {
                let mut tree = FileTree::new(Options::default());
                tree.set_files(files.to_vec());
                tree.set_status_filter(filter);
                let rows = tree.rows();
                let row = rows.iter().find(|row| row.node.path() == path);
                let mut paths: Vec<String> = row
                    .into_iter()
                    .flat_map(|row| tree.diff_paths(row.node))
                    .map(|path| path.to_string())
                    .collect();
                paths.sort();
                paths
            };
        let files = [
            renamed("dir/file1", "file1"),
            File {
                short_status: *b" R",
                ..renamed("dir/file2-renamed", "dir/file2")
            },
            file(b"M ", "dir/sub/file3"),
            renamed("file4", "dir/sub/file4"),
            file(b"M ", "file5"),
        ];
        assert_eq!(diff_paths(&files, "dir/sub/file3", None), ["dir/sub/file3"]);
        assert_eq!(
            diff_paths(&files, "dir/file1", None),
            ["dir/file1", "file1"]
        );
        assert_eq!(diff_paths(&files, "dir", None), ["dir", "file1", "file4"]);
        assert_eq!(diff_paths(&files, "dir/sub", None), ["dir/sub", "file4"]);
        assert_eq!(diff_paths(&files, ".", None), ["."]);
        assert_eq!(
            diff_paths(&files, "dir", Some(StatusFilter::Staged)),
            [
                "dir/file1",
                "dir/sub/file3",
                "dir/sub/file4",
                "file1",
                "file4"
            ],
            "only the files shown"
        );

        let moved = [
            renamed("dir/a", "src/a"),
            renamed("dir/b", "src/nested/b"),
            renamed("dir/c", "src/nested/c"),
            file(b"M ", "unrelated"),
        ];
        assert_eq!(diff_paths(&moved, "dir", None), ["dir", "src"]);
        let moved_down = [
            renamed("a/b/c", "a/c"),
            file(b"M ", "a/b/d"),
            file(b"M ", "unrelated"),
        ];
        assert_eq!(diff_paths(&moved_down, "a/b", None), ["a"]);
        let partly_moved = [
            renamed("dir/a", "src/a"),
            renamed("dir/b", "src/nested/b"),
            file(b"M ", "src/nested/c"),
        ];
        assert_eq!(
            diff_paths(&partly_moved, "dir", None),
            ["dir", "src/a", "src/nested/b"]
        );
    }

    #[test]
    fn has_the_files_in_what_replaced_a_file() {
        let tree = tree(Options::default(), &["x", "x/mine"]);
        let files = |row: usize| -> Vec<String> {
            let files = tree.rows()[row].node.files();
            files.map(|file| file.path.to_string()).collect()
        };
        assert_eq!(files(0), ["x", "x/mine"]);
        assert_eq!(files(1), ["x"]);
    }

    #[test]
    fn has_a_deleted_file_and_the_new_one_at_its_path() {
        for layout in [Layout::Tree, Layout::Flat] {
            let mut tree = FileTree::new(Options {
                layout,
                ..Options::default()
            });
            let files = [file(b"D ", "a/x"), file(b"??", "a/x"), file(b"??", "b")];
            tree.set_files(files.to_vec());
            let rows = tree.rows();
            let row = rows.iter().find(|row| row.node.path() == "a/x");
            let found: Vec<&File> = row.into_iter().flat_map(|row| row.node.files()).collect();
            assert_eq!(found, [&files[0], &files[1]]);
            assert_eq!(
                rows[0].node.files().count(),
                if layout == Layout::Tree { 3 } else { 2 }
            );
        }
    }

    #[test]
    fn leaves_out_rows_inside_a_directory_also_chosen() {
        let tree = tree(Options::default(), &["a/x", "a/y", "b/z", "c"]);
        let paths = |rows| -> Vec<String> {
            let nodes = tree.nodes(rows);
            nodes.iter().map(|node| node.path().to_string()).collect()
        };
        // ., a, a/x, a/y, b, b/z, c
        assert_eq!(paths(0..=6), ["."]);
        assert_eq!(paths(1..=5), ["a", "b"]);
        assert_eq!(paths(2..=4), ["a/x", "a/y", "b"]);
        assert_eq!(paths(3..=3), ["a/y"]);
        assert_eq!(paths(6..=9), ["c"]);
    }

    fn file(status: &[u8; 2], path: &str) -> File {
        File {
            path: path.into(),
            previous_path: None,
            short_status: *status,
            conflict_marker_size: poorgit_git::MARKER_SIZE,
            is_generated: false,
            stamp: None,
        }
    }

    fn tree(options: Options, paths: &[&str]) -> FileTree {
        let mut tree = FileTree::new(options);
        tree.set_files(paths.iter().map(|path| file(b" M", path)).collect());
        tree
    }

    /// Each visible row as its indentation, path, and a `/` for a directory.
    fn render(tree: &FileTree) -> Vec<String> {
        assert_eq!(tree.row_count(), tree.rows().len());
        tree.rows()
            .iter()
            .map(|row| {
                let slash = if row.node.is_file() { "" } else { "/" };
                format!(
                    "{}{}{slash}",
                    "  ".repeat(row.depth),
                    row.node.internal_path
                )
            })
            .collect()
    }

    fn without_root_item() -> Options {
        Options {
            show_root_item: false,
            ..Options::default()
        }
    }

    #[test]
    fn builds_nothing_from_no_files() {
        assert_eq!(render(&tree(Options::default(), &[])), Vec::<String>::new());
    }

    #[test]
    fn squashes_the_root_item_into_its_only_directory() {
        let tree = tree(Options::default(), &["dir1/a", "dir1/b"]);
        assert_eq!(render(&tree), ["./dir1/", "  ./dir1/a", "  ./dir1/b"]);
        assert_eq!(tree.rows()[0].node.compression_level, 1);
        assert_eq!(tree.rows()[0].node.paths(), ["dir1", "."]);
    }

    #[test]
    fn builds_files_in_one_directory_without_a_root_item() {
        let tree = tree(without_root_item(), &["dir1/a", "dir1/b"]);
        assert_eq!(render(&tree), ["dir1/", "  dir1/a", "  dir1/b"]);
        assert_eq!(tree.rows()[0].node.compression_level, 0);
    }

    #[test]
    fn compresses_directories_with_one_directory_in_them() {
        let tree = tree(Options::default(), &["dir1/dir3/a", "dir2/dir4/b"]);
        assert_eq!(
            render(&tree),
            [
                "./",
                "  ./dir1/dir3/",
                "    ./dir1/dir3/a",
                "  ./dir2/dir4/",
                "    ./dir2/dir4/b"
            ]
        );
        assert_eq!(tree.rows()[1].node.compression_level, 1);
        assert_eq!(tree.rows()[1].node.paths(), ["dir1/dir3", "dir1"]);
    }

    #[test]
    fn compresses_directories_without_a_root_item() {
        let tree = tree(without_root_item(), &["dir1/dir3/a", "dir2/dir4/b"]);
        assert_eq!(
            render(&tree),
            ["dir1/dir3/", "  dir1/dir3/a", "dir2/dir4/", "  dir2/dir4/b"]
        );
    }

    #[test]
    fn leaves_out_the_root_item_above_a_lone_file() {
        assert_eq!(render(&tree(Options::default(), &["a"])), ["./a"]);
    }

    #[test]
    fn sorts_by_path_in_tree_mode_even_with_conflicts() {
        let mut tree = FileTree::new(Options::default());
        tree.set_files(vec![file(b" M", "b"), file(b"UU", "z"), file(b" M", "a")]);
        assert_eq!(render(&tree), ["./", "  ./a", "  ./b", "  ./z"]);
    }

    #[test]
    fn sorts_by_the_configured_order() {
        let paths = ["B", "a/x", "c"];
        let render_sorted = |sort_order, sort_case_sensitive| {
            let options = Options {
                sort_order,
                sort_case_sensitive,
                ..without_root_item()
            };
            render(&tree(options, &paths))
        };
        assert_eq!(
            render_sorted(SortOrder::Mixed, true),
            ["B", "a/", "  a/x", "c"]
        );
        assert_eq!(
            render_sorted(SortOrder::Mixed, false),
            ["a/", "  a/x", "B", "c"]
        );
        assert_eq!(
            render_sorted(SortOrder::FoldersFirst, true),
            ["a/", "  a/x", "B", "c"]
        );
        assert_eq!(
            render_sorted(SortOrder::FilesFirst, true),
            ["B", "c", "a/", "  a/x"]
        );
    }

    #[test]
    fn lists_conflicts_then_tracked_then_untracked_files_when_flat() {
        let mut tree = FileTree::new(Options {
            layout: Layout::Flat,
            ..Options::default()
        });
        tree.set_files(vec![
            file(b"??", "a2"),
            file(b"??", "a1"),
            file(b"UU", "c2"),
            file(b"UU", "c1"),
            file(b" M", "dir/b2"),
            file(b" M", "b1"),
        ]);
        assert_eq!(
            render(&tree),
            ["./c1", "./c2", "./b1", "./dir/b2", "./a1", "./a2"]
        );
    }

    #[test]
    fn lists_a_commits_added_files_among_the_others_when_flat() {
        let mut tree = FileTree::new(Options {
            layout: Layout::Flat,
            groups_by_state: false,
            ..without_root_item()
        });
        tree.set_files(vec![file(b"A ", "a"), file(b"M ", "b")]);
        assert_eq!(render(&tree), ["a", "b"]);
    }

    #[test]
    fn toggles_between_a_tree_and_a_flat_list() {
        let mut tree = tree(without_root_item(), &["dir/a", "b"]);
        tree.set_layout(tree.layout().toggled());
        assert_eq!(render(&tree), ["b", "dir/a"]);
        tree.set_layout(tree.layout().toggled());
        assert_eq!(render(&tree), ["b", "dir/", "  dir/a"]);
    }

    #[test]
    fn shows_one_entry_for_a_path_git_reports_twice() {
        let mut tree = FileTree::new(without_root_item());
        tree.set_files(vec![file(b"D ", "a"), file(b"??", "a")]);
        let rows = tree.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].node.file, Some(file(b"D ", "a")));
    }

    #[test]
    fn collapses_and_expands_directories() {
        let mut tree = tree(without_root_item(), &["dir1/a", "dir1/sub/b", "dir2/c"]);
        let dir1 = tree.rows()[0].node.clone();
        tree.toggle_collapsed(0);
        assert!(tree.is_collapsed(&dir1));
        assert_eq!(render(&tree), ["dir1/", "dir2/", "  dir2/c"]);
        tree.toggle_collapsed(0);
        assert_eq!(
            render(&tree),
            [
                "dir1/",
                "  dir1/a",
                "  dir1/sub/",
                "    dir1/sub/b",
                "dir2/",
                "  dir2/c"
            ]
        );
        tree.collapse_all();
        assert_eq!(render(&tree), ["dir1/", "dir2/"]);
        tree.expand_all();
        assert_eq!(render(&tree).len(), 6);
    }

    #[test]
    fn reveals_a_file_in_collapsed_directories() {
        for show_root_item in [true, false] {
            let options = Options {
                show_root_item,
                ..Options::default()
            };
            let mut tree = tree(options, &["a/b/file", "a/file", "c/file"]);
            tree.collapse_all();
            let row = tree.reveal(b"a/b/file".as_bstr());
            let revealed = row.and_then(|row| Some(tree.rows().get(row)?.node.path().to_owned()));
            assert_eq!(revealed, Some("a/b/file".into()));
            let shown = render(&tree);
            assert!(!shown.iter().any(|row| row.contains("c/file")), "{shown:?}");
            assert_eq!(tree.reveal(b"gone".as_bstr()), None);
        }
    }

    #[test]
    fn keeps_directories_collapsed_across_status_refreshes() {
        let mut tree = tree(without_root_item(), &["dir/a", "dir/b"]);
        tree.toggle_collapsed(0);
        tree.set_files(vec![file(b" M", "dir/a"), file(b" M", "dir/c")]);
        assert_eq!(render(&tree), ["dir/"]);
    }

    fn names(tree: &FileTree) -> Vec<String> {
        tree.rows()
            .iter()
            .map(|row| row.name().to_string())
            .collect()
    }

    #[test]
    fn names_rows_by_what_their_directory_leaves_out() {
        let with_root_item = tree(Options::default(), &["dir1/dir3/a", "dir2/b", "c"]);
        assert_eq!(
            names(&with_root_item),
            ["/", "c", "dir1/dir3", "a", "dir2", "b"]
        );
        let without = tree(without_root_item(), &["dir1/a", "dir1/b"]);
        assert_eq!(names(&without), ["dir1", "a", "b"]);
    }

    #[test]
    fn names_the_squashed_root_item_by_its_directory() {
        assert_eq!(
            names(&tree(Options::default(), &["dir1/a", "dir1/b"])),
            ["dir1", "a", "b"]
        );
    }

    #[test]
    fn names_flat_rows_by_their_whole_path() {
        let options = Options {
            layout: Layout::Flat,
            ..Options::default()
        };
        assert_eq!(names(&tree(options, &["dir/a", "b"])), ["b", "dir/a"]);
    }

    #[test]
    fn shows_files_in_the_order_given_once_asked_to() {
        let paths = ["app/main", "app/new", "lib/money"];
        let mut shown = tree(without_root_item(), &paths);
        shown.set_layout(Layout::Ordered);
        assert!(!shown.is_ordered());
        assert_eq!(names(&shown), paths, "by path until there is an order");
        shown.set_order(["lib/money", "app/main"].map(BString::from).to_vec());
        assert!(shown.is_ordered());
        assert_eq!(
            names(&shown),
            ["lib/money", "app/main", "app/new"],
            "a file without a place is last"
        );
        shown.set_layout(Layout::Flat);
        assert_eq!(names(&shown), paths);
        shown.set_layout(Layout::Tree);
        assert_eq!(names(&shown), ["app", "main", "new", "lib", "money"]);
    }

    #[test]
    fn names_a_rename_by_both_paths() {
        let mut tree = FileTree::new(without_root_item());
        let renamed = |path: &str, previous_path: &str| File {
            previous_path: Some(previous_path.into()),
            ..file(b"R ", path)
        };
        tree.set_files(vec![
            renamed("dir/new", "dir/old"),
            renamed("dir/moved", "elsewhere"),
        ]);
        assert_eq!(names(&tree), ["dir", "elsewhere → moved", "old → new"]);
    }
}
