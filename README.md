<h1 align="center">
<img width="300px" src="assets/logo.png" />

[![CI][s0]][l0] [![crates][s1]][l1] ![MIT][s2] [![UNSAFE][s3]][l3] [![TWEET][s6]][l6] [![dep_status][s7]][l7] [![discord][s8]][l8]

</h1>

[s0]: https://github.com/gitui-org/gitui/workflows/CI/badge.svg
[l0]: https://github.com/gitui-org/gitui/actions
[s1]: https://img.shields.io/crates/v/gitui.svg
[l1]: https://crates.io/crates/gitui
[s2]: https://img.shields.io/badge/license-MIT-blue.svg
[s3]: https://img.shields.io/badge/unsafe-forbidden-success.svg
[l3]: https://github.com/rust-secure-code/safety-dance/
[s6]: https://img.shields.io/twitter/follow/extrawurst?label=follow&style=social
[l6]: https://twitter.com/intent/follow?screen_name=extrawurst
[s7]: https://deps.rs/repo/github/gitui-org/gitui/status.svg
[l7]: https://deps.rs/repo/github/gitui-org/gitui
[s8]: https://img.shields.io/discord/1176858176897953872
[l8]: https://discord.gg/rQNeEnMhus

<h5 align="center">GitUI provides you with the comfort of a git GUI but right in your terminal</h1>

> [!NOTE]
> **This is a personal fork** of [gitui](https://github.com/gitui-org/gitui) (maintained by [@jianshanbushishan](https://github.com/jianshanbushishan), regularly merged with upstream `master`).
> On top of upstream it adds native in-process side-by-side & unified diffs with syntect highlighting and word-diff, built-in conflict resolver, lightweight Interactive Rebase, global Go-to-Line, live theme switching, inline raster image previews, in-file content search, unified `config.ron`, large-repo performance work, and many UX refinements — see [Fork Enhancements](#fork-enhancements) for the full list.

![](demo.gif)

## <a name="table-of-contents"></a> Table of Contents

1. [Features](#features)
   - [Fork Enhancements over upstream](#fork-enhancements)
2. [Motivation](#motivation)
3. [Benchmarks](#bench)
4. [Roadmap](#roadmap)
5. [Limitations](#limitations)
6. [Installation](#installation)
7. [Build](#build)
8. [FAQs](#faqs)
9. [Diagnostics](#diagnostics)
10. [Color Theme](#theme)
11. [Key Bindings](#bindings)
12. [Sponsoring](#sponsoring)
13. [Inspiration](#inspiration)
14. [Contributing](#contributing)
15. [Contributors](#contributors)

## 1. <a name="features"></a> Features <small><sup>[Top ▲](#table-of-contents)</sup></small>

- Fast and intuitive **keyboard only** control
- Context based help (**no need to memorize** tons of hot-keys)
- Inspect, commit, and amend changes (incl. hooks: *pre-commit*,*commit-msg*,*post-commit*,*prepare-commit-msg*)
- Stage, unstage, revert and reset files, hunks and lines
- Stashing (save, pop, apply, drop, and inspect)
- Push / Fetch to / from remote
- Branch List (create, rename, delete, checkout, remotes)
- Browse / **Search** commit log, diff committed changes
- Responsive terminal UI
- Async git API for fluid control
- gpg commit signing with shortcomings (see [#97](https://github.com/gitui-org/gitui/issues/97)))

### <a name="fork-enhancements"></a> Fork Enhancements <small><sup>[Top ▲](#table-of-contents)</sup></small>

Everything in this section is added or changed on top of upstream gitui (the fork is regularly merged with upstream `master`). Detailed per-release notes live in [CHANGELOG.md](./CHANGELOG.md).

#### Native in-process diffs (Side-by-Side & Unified)

- Diffs are rendered natively in-process with `syntect` (`two-face`) syntax highlighting and cached per-hunk LCS **word-level diff highlighting** — **native Side-by-Side is the default diff mode**, and `Alt+P` cycles between Side-by-Side and Unified (no external `delta` subprocess required).
- Press `f` while the diff pane is focused to **search within the diff** with inline match highlighting (active match bold + reversed); press `Shift+L` (`GotoLine`) to jump directly to any 1-based line number (`-1` for last line); press `[` / `]` in the Status diff pane to step to the previous/next changed file without leaving the diff.
- Horizontal scrolling and CJK/double-width clipping work across both Side-by-Side and Unified modes using Unicode grapheme display width, with `0`/`$` horizontal line start/end jumps.
- All gitui workflows work identically in Side-by-Side and Unified views: stage/unstage hunk & lines, reset hunk & lines, clean gutter-free copy, exact source-line jump into external editor, and per-file `(+added -deleted)` counters in the diff title.
- Native diff tints and syntax themes automatically follow the active **Live Theme** (`Auto` / `Dark` / `Light` / `High Contrast` / `Custom`), with OS light/dark detection on Windows, macOS, and Linux.

#### Built-in File Previews, Images & Conflict Resolver

- File previews use the in-process `syntect` highlighter with a clean line-number gutter, 4 MiB memory guard, and in-memory directory tree listings (`preview_tree_depth`), requiring zero external `bat`/`eza`/`ls` subprocesses. `.svg` files preview directly as syntax-highlighted XML source without `resvg`.
- **Raster images** (`png`, `jpeg`, `gif`, `webp`) render inline in preview panes via [ratatui-image](https://github.com/benjajaja/ratatui-image) terminal image protocols on a background thread (capped at 800 px per edge).
- **Merge/Rebase Conflict Resolver (`R`)**: when a working-tree file has conflict markers (`<<<<<<<` / `=======` / `>>>>>>>`, including `diff3`/`zdiff3`), press `R` in Status (or via Command Palette) to open the interactive side-by-side resolver (`1`/`o` Accept Ours, `2`/`t` Accept Theirs, `3`/`b` Accept Both, `O`/`T` Accept All, `n`/`p` Next/Prev conflict, `u` Undo, `e` External Editor at conflict line, `s` Mark Resolved & Stage).
- **Global Go-to-Line (`Shift+L`)**: jump to any 1-based line number (or `-1` for last line) across Diff, File Preview, and Blame views.
- **Live Theme Switching**: switch between `Auto`, `Dark`, `Light`, `High Contrast`, and `Custom` live in Options or Command Palette (`Ctrl+P`) with instant UI + syntax + diff repainting and zero restart.
- Press `f` while the preview pane is focused to **search within the file content** and jump between matches.

#### Editor integration

- `e` opens the external editor **at the source line under the cursor** (`nvim +42 src/main.rs`) — in the status diff, inspect-commit, compare-commits and file-history views.
- `e` (edit file) and `c` (commit) also work while a diff pane is focused, not just from the file tree.
- Windows fixes: backslashes in configured editor paths are preserved, and the `VISUAL` environment variable is honored.

#### Status tab & popups

- The Staged and Unstaged panes show live `(+N -M)` line-stat totals, and the Unstaged pane also shows the current branch with ahead/behind counts, on their top borders. The stats are computed off the UI thread via a single bulk diff.
- The commit popup opens as an expanded multiline editor (`64% × 40%`), shows the active branch, staged summary, live character counter, and `>50`-character first-line warning on its borders, renders **50/72-character column guides** (`┬`/`┆`), accepts `Shift+Enter`/`Alt+Enter` as newline, and **persists the message draft and cursor position** across sessions and restarts (per-repo).
- Press `Ctrl+t` in the commit popup to open a **Conventional Commits quick-picker** (`feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`, `revert`, selectable via `1–9` or `Enter`), preserving any existing `(scope)`, `!`, and body text.
- Press `f` to search the changed paths in **Changes**, branches, tags and remotes in **Refs**, or files in **Git LFS**. The list updates as you type. Press `Enter` to navigate the results or `Esc` to clear the search.
- Press `u` to pull in **Changes**. In the local and remote branch lists, `Alt+f` opens the fuzzy branch finder.
- Pushing (branches and tags) and stash apply ask for confirmation first.
- During a branch push or fetch, `Esc` hides the progress dialog. GitUI reports the result when the operation finishes. During the fetch step of a pull, `Esc` lets the fetch finish and skips integration.

#### Command Palette, layout & UI ergonomics

- Press `Ctrl+P` to open a fuzzy-searchable **Command Palette** for tabs, popups, diff mode/zoom, split adjustments, mouse toggle, and common Git actions.
- Press `z` to **toggle full-pane zoom** on the right/preview pane across **Status**, **Logs**, **Stashes**, and **Files** views (including commit-inspect/compare/file-history popups).
- Resize split panes with `<` / `>` (`5%` steps, clamped to `15%–75%`) or drag the divider with the mouse; when mouse support is enabled (or while hovering/dragging), a visible split drag handle (`┃`/`╋`) marks the seam, and adjusted ratios save globally to `config.ron`.
- Non-blocking bottom-right **toast notifications** confirm actions like copy or warn on missing signoff metadata (auto-dismissing or click-to-dismiss), alongside dimmed backdrops behind modal popups, styled command-bar keycaps, and higher-contrast light/dark theme colors.

#### Mouse controls

Press `o` to open **Options** and enable **Mouse support**. Hold `Shift` to select terminal text in terminals that support this override.

- Click a file to update its preview. Click the directory arrow or double-click the directory name to expand or collapse it. Double-click a changed file to enlarge its preview.
- In commit details, comparisons and file history, scroll over the pane you want to read. Click a diff line to focus it. Right-click to leave the enlarged preview, then right-click again to go back.
- Double-click a commit, stash, file history entry or blame line to inspect its commit. Double-click a file in inline commit details to open the inspector on that file.
- Click search and stash checkboxes, a conventional commit type or a copy option directly. In checkout and reset dialogs, select a mode and use the separate confirmation button. In the commit actions menu, checkout and revert require a double-click.

#### Revlog & commit details

- **Lightweight Interactive Rebase (`i`)**: select an ancestor commit on `HEAD` in **History** and press `i` to open the fullscreen rebase planner for `selected..=HEAD` supporting `[p]`ick, `[r]`eword (with inline multiline message editor), `[s]`quash, `[f]`ixup, `[d]`rop, `Space` cycle, and `[Shift+↑/↓]` / `[K/J]` reordering. Backed by an atomic in-memory `git2` replay engine (SHA-preserving fast-forward prefix, reflog entry, and zero repository corruption on conflict with exact conflicting file paths reported).
- In **Logs**, press `b` to open the branch popup, then `v` (**View history**) to browse a selected local or remote branch without checking it out; `Enter` still checks out the branch. Remote history uses the remote-tracking refs already available locally.
- The log title shows `viewing` while browsing another branch. `Esc` clears an active search first, then returns to `HEAD` history. Navigation, commit details, diffs, copying and search remain available; reset, reword, revert, interactive rebase, checkout, tag and push actions in the log are disabled in this mode.
- Commit details has a 3-way focus cycle `Info → Message → Files`; `y` copies the commit hash, the full commit message, or the whole author/date/sha/tags block, depending on which pane is focused.
- The Info pane is focusable with its own scrollbar and shows tags inline on one line; the author column keeps a stable fixed width; focused Files/Message panes show scrollbars when content overflows.
- Log search filters the commit list to matches by default. Uncheck **filter results** in the search popup to keep the full history visible with matching commits highlighted; `Ctrl+N`/`Ctrl+P` jump between matches with viewport centering, and `j`/`k`/`g`/`G` navigate the visible list. `Esc` clears the search and restores the full history. Filename search is disabled by default for speed, and per-thread mailmap caching speeds up huge/NFS repositories.
- In the Files tab, select a file or directory and press `Shift+H` (**History**) to browse commits that changed that path. Directory history shows the commit list without a diff or blame pane. Press `f` in the history popup to search within that file or directory's history; results stay filtered until `Esc` clears the search.
- The fuzzy file finder includes directories, so you can select a folder in the Files tab and open its history; an exact directory-name match appears first.

#### Copy popup

- `Shift+Y` opens a copy popup that offers copying the file path or the **entire file content** (from the working tree in the Status tab, or from the selected revision in the files tree), with a labeled confirmation popup showing what was copied.

#### Performance (large repositories)

Tuned on giant working trees such as Unreal Engine projects:

- Status refreshes are coalesced and remote-progress notifications throttled, keeping the UI responsive during fetch/push.
- Line stats, log search and image encoding are moved off the UI thread; revlog and preview layout/rendering are cached.
- Fixed a stage/unstage hang and slow staging on large repos; commit search caches mailmap per thread.
- Only visible content is rendered during background updates; status-scan errors are shown instead of leaving the file list loading indefinitely.

#### Windows & CJK robustness

- Wide (CJK/emoji) graphemes no longer visually overflow popup borders, truncate wrapped delta lines, or break layout — a class of fixes across the diff view and popups.
- OS-theme detection (Windows, macOS, Linux) for the `Auto` theme preset and true-color output as described above.
- SSH authentication falls back to default private keys when the agent has no usable key; Windows uses the OpenSSL-backed libssh2 build.

#### New configuration options

All Options popup settings are unified in a single global `config.ron` in the
user configuration directory (`%APPDATA%\gitui\config.ron` on Windows,
`~/.config/gitui/config.ron` on Linux/macOS): **Show untracked**, **Diff Mode**,
**Ignore whitespaces**, **Context lines**, **Inter hunk lines**, **External diff
tool**, **AI Backend**, **Theme**, **Language**, **Mouse support**, and
**Left pane width**. Legacy
`options.ron` files are automatically migrated into `config.ron` on first launch
and backed up to `options.ron.bak`.

Under **Left pane width**, use Left/Right to set each tab independently.
History and Stashes show the split when details are open. **Detail popups**
controls the shared width for commit inspection, commit comparison, file
history, and revision files. Existing configurations keep their previous
widths when you start adjusting individual tabs.

Repository state in `.git/gitui` keeps only per-repo session data (last tab,
commit message history, and commit draft + cursor).

In the global `config.ron` (all optional):

```ron
(
    // Left pane widths in percent, in tab order
    status_left_ratio: Some(50),  // Changes
    log_left_ratio: Some(60),     // History
    refs_left_ratio: Some(60),
    files_left_ratio: Some(50),
    stashes_left_ratio: Some(60),
    lfs_left_ratio: Some(60),
    // Detail popups
    detail_left_ratio: Some(50),
    // recursion depth of the folder tree preview (default 2, clamped to [1, 10])
    preview_tree_depth: Some(3),
)
```

#### External diff tools

With a file diff focused, or a file selected in a list offering `Diff →`, press
`d` (`ExternalDiff`) to compare its complete old/new versions in
Beyond Compare (default), Neovim, or VS Code. In Options, select **External diff
tool** and use Left/Right to cycle through the tools. The choice is saved
immediately and globally in `config.ron`.

Merge the settings in [external-diff.ron](external-diff.ron) into your global
`config.ron` to customize executable paths, argument arrays, and optional
`terminal: Some(true)` (for TUI viewers that take over the terminal). `{left}` and
`{right}` expand to temporary snapshots; keep the tool's wait behavior enabled.
Beyond Compare and VS Code run in the background while GitUI remains usable.
Neovim uses the current terminal and returns to GitUI when closed.
Snapshots are discarded when the viewer closes, so edits there do not modify
the worktree. The `external_diff` key binding is configurable; the default
binding for resetting selected diff lines is now `Alt+d` (Vim preset: `u`).

#### AI commit messages

In **Options**, select **AI Backend** and use Left/Right to choose **Pi coding
agent** or **Custom command**. The choice defaults to **Disabled** and is saved
immediately and globally. In the commit popup, press `Ctrl+g` to generate an editable draft from staged
changes (if a manual draft is already present, press `Ctrl+g` a second time
within 5 seconds to confirm replacing it). An animated spinner and elapsed
timer appear while generating; `Esc` cancels, and `Ctrl+z` restores the
pre-AI draft via **Undo AI**. Review and edit the draft, then use the usual
commit key. Generation never commits automatically.
The draft follows the language and format of the 5 most recent repository
commit messages, including their subject conventions and body structure.
The selected agent may send the staged patch and those messages to its model
provider.

The Pi backend requires `pi` on `PATH` and uses Pi's configured model and
credentials. GitUI runs Pi once in print mode without tools, extensions,
skills, project context files, or a saved session. Style instructions, recent
commit messages, and the staged patch are passed on stdin. Surrounding backticks
and Markdown code fences are removed from the final text before it becomes the
draft.

For a different agent, configure a command in your global `config.ron`:

```ron
(
    ai_commit_command: Some((
        command: "my-commit-message-agent",
        args: ["--print"],
    )),
)
```

Select **Custom command** in Options. The program receives style instructions,
recent commit messages, and the staged patch on stdin, runs from the repository
root, and must write only the commit message to stdout. Arguments are passed
directly, without a shell. You can also set
`ai_commit_backend: Some(Pi)` or `Some(Command)` in global `config.ron` as a
default until a backend is selected in Options. GitUI sends the complete
UTF-8 text patch without an input byte limit; the configured agent's model
context limit still applies. Binary files and non-UTF-8 text are represented
by their paths. The command times out after 90 seconds. A result is discarded if the
draft or staged changes changed while it was running.

#### Miscellaneous

- The binary version starts with the Cargo package version; development builds append the current Git revision (and `-dirty` for tracked changes). Release builds use the package version alone.
- The focused pane border and title, and the selected tab, use distinct theme colors.
- Fetch and push show progress; force push checks the remote-tracking lease and reports when a fetch is needed.
- Dependency stack consolidated on `git2` 0.21 + `ratatui` 0.30 + `syntect`/`two-face` (all `gix-*`, `resvg`, and external preview subprocess pipelines removed).

## 2. <a name="motivation"></a> Motivation <small><sup>[Top ▲](#table-of-contents)</sup></small>

I do most of my git work in a terminal but I frequently found myself using git GUIs for some use-cases like: index, commit, diff, stash, blame and log.

Unfortunately popular git GUIs all fail on giant repositories or become unresponsive and unusable.

GitUI provides you with the user experience and comfort of a git GUI but right in your terminal while being portable, fast, free and opensource.

## 3. <a name="bench"></a> Benchmarks <small><sup>[Top ▲](#table-of-contents)</sup></small>

For a [RustBerlin meetup presentation](https://youtu.be/rpilJV-eIVw?t=5334) ([slides](https://github.com/extrawurst/gitui-presentation)) I compared `lazygit`,`tig` and `gitui` by parsing the entire Linux git repository (which contains over 900k commits):

|           | Time       | Memory (GB) | Binary (MB) | Freezes   | Crashes   |
| --------- | ---------- | ----------- | ----------- | --------- | --------- |
| `gitui`   | **24 s** ✅ | **0.17** ✅  | 10         | **No** ✅  | **No** ✅  |
| `lazygit` | 57 s       | 2.6         | 25          | Yes       | Sometimes |
| `tig`     | 4 m 20 s   | 1.3         | **0.6** ✅   | Sometimes | **No** ✅  |

## 4. <a name="roadmap"></a> Road(map) to 1.0 <small><sup>[Top ▲](#table-of-contents)</sup></small>

These are the high level goals before calling out `1.0`:

* visualize branching structure in log tab ([#81](https://github.com/gitui-org/gitui/issues/81))
* interactive rebase ([#32](https://github.com/gitui-org/gitui/issues/32))

### Git LFS

Install Git and Git LFS and configure the repository with `git lfs install --local`.
GitUI supports LFS status and pointer metadata, whole-file staging and restore,
branch checkout, fast-forward pull, and branch/tag push via the repository's
pre-push hook.
Checkout restores added or changed LFS files from the local cache and leaves
unchanged pointers alone. Press `Ctrl+L` to open Git LFS and
download objects for the current commit or restore existing pointers from cache
with a live progress modal (transfer gauge, object count, and downloaded bytes).
On the LFS Files tab, `r` restores the marked files or the current file from
cache. Use `Alt+r` to restore all cached pointers and `R` to refresh the list.
`Esc` cancels a download until GitUI starts writing files to the working tree.
GitUI scans the full LFS inventory and local cache only when the LFS tab is
visible. Returning to the tab reuses the last scan in this session until an
input changes. Press `R` there to force a new scan.
A fast-forward pull downloads LFS content for added or changed files, respecting
the repository's LFS path filters and skip-smudge settings. If a download fails
after the branch advances, use the Git LFS menu to retry the affected files.
Reset All keeps staged changes and restores LFS files using the local cache.
A custom pre-push hook must invoke Git LFS for uploads to run.
LFS transfers use Git's credential configuration. Extension-filtered LFS files
require an existing commit for local restoration.

Use Git on the command line for LFS stash, merge, rebase, revert, reword, hard
reset and other unsupported worktree operations. LFS files are staged as a whole.

## 5. <a name="limitations"></a> Known Limitations <small><sup>[Top ▲](#table-of-contents)</sup></small>

- no sparse repo support (see [#1226](https://github.com/gitui-org/gitui/issues/1226))
- *credential.helper* for https needs to be **explicitly** configured (see [#800](https://github.com/gitui-org/gitui/issues/800))

Currently, this tool does not fully substitute the _git shell_, however both tools work well in tandem.

The priorities for `gitui` are on features that are making me mad when done on the _git shell_, like stashing, staging lines or hunks. Eventually, I will be able to work on making `gitui` a one stop solution - but for that I need help - this is just a spare time project for now.

All support is welcomed! Sponsors as well! ❤️

## 6. <a name="installation"></a> Installation <small><sup>[Top ▲](#table-of-contents)</sup></small>

GitUI is in beta and may contain bugs and missing features. However, for personal use it is reasonably stable and is being used while developing itself.

<a href="https://repology.org/project/gitui/versions">
    <img src="https://repology.org/badge/vertical-allrepos/gitui.svg" alt="Packaging status" align="right">
</a>

### Various Package Managers

<details>
  <summary>Install Instructions</summary>

##### [Arch Linux](https://archlinux.org/packages/extra/x86_64/gitui/)

```sh
sudo pacman -S gitui
```

##### Fedora

```sh
sudo dnf install gitui
```

##### Gentoo
Available in [dm9pZCAq overlay](https://github.com/gentoo-mirror/dm9pZCAq)

```sh
sudo eselect repository enable dm9pZCAq
sudo emerge --sync dm9pZCAq
sudo emerge dev-vcs/gitui::dm9pZCAq
```

##### [openSUSE](https://software.opensuse.org/package/gitui)

```sh
sudo zypper install gitui
```

##### Homebrew (macOS)

```sh
brew install gitui
```

##### [MacPorts (macOS)](https://ports.macports.org/port/gitui/details/)

```sh
port install gitui
```

##### [Winget](https://github.com/microsoft/winget-pkgs/tree/master/manifests/s/StephanDilly/gitui) (Windows)

```
winget install gitui
```

##### [Scoop](https://github.com/ScoopInstaller/Main/blob/master/bucket/gitui.json) (Windows)

```
scoop install gitui
```

##### [Chocolatey](https://chocolatey.org/packages/gitui) (Windows)

```
choco install gitui
```

##### [Mise](https://github.com/jdx/mise)

```shell
mise use -g gitui@latest
```

##### [Nix](https://search.nixos.org/packages?channel=unstable&show=gitui&from=0&size=50&sort=relevance&query=gitui) (Nix/NixOS)

Nixpkg
```
nix-env -iA nixpkgs.gitui
```
NixOS
```
nix-env -iA nixos.gitui
```

##### [Termux](https://github.com/termux/termux-packages/tree/master/packages/gitui) (Android)

```
pkg install gitui
```

##### [Anaconda](https://anaconda.org/conda-forge/gitui)
```
conda install -c conda-forge gitui
```

</details>

### Release Binaries

[Available for download in releases](https://github.com/gitui-org/gitui/releases)

Binaries available for:

#### Linux

- gitui-linux-x86_64.tar.gz (linux musl statically linked)
- gitui-linux-aarch64.tar.gz (linux on 64 bit arm)
- gitui-linux-arm.tar.gz
- gitui-linux-armv7.tar.gz

All contain a single binary file

#### macOS

- gitui-mac.tar.gz (arm64)
- gitui-mac-x86.tar.gz (intel x86)

#### Windows

- gitui-win.tar.gz (single 64bit binary)
- gitui-win.msi (64bit Installer package)

### Nightly Builds

see [NIGHTLIES.md](./NIGHTLIES.md)

## 7. <a name="build"></a> Build <small><sup>[Top ▲](#table-of-contents)</sup></small>

### Requirements

- Minimum supported `rust`/`cargo` version: `1.88`
  - See [Install Rust](https://www.rust-lang.org/tools/install)

- To build openssl dependency (see https://docs.rs/openssl/latest/openssl/)
  - perl >= 5.12 (strawberry perl works for windows https://strawberryperl.com/)
  - a c compiler (msvc, gcc or clang, cargo will find it)

- To run the complete test suite python is required (and it must be invocable as `python`)

### Cargo Install

The simplest way to start playing around with `gitui` is to have `cargo` build and install it with `cargo install gitui --locked`. If you are not familiar with rust and cargo: [Getting Started with Rust](https://doc.rust-lang.org/book/ch01-00-getting-started.html)

### Cargo Features
#### trace-libgit
enable `libgit2` tracing

works if `libgit2` built with `-DENABLE_TRACE=ON`

this feature enabled by default, to disable: `cargo install --no-default-features`

## 8. <a name="faqs"></a> FAQs <small><sup>[Top ▲](#table-of-contents)</sup></small>

see [FAQs page](./FAQ.md)

## 9. <a name="diagnostics"></a> Diagnostics <small><sup>[Top ▲](#table-of-contents)</sup></small>

To run with logging enabled run `gitui -l`.

This will log to:

- macOS: `$HOME/Library/Caches/gitui/gitui.log`
- Linux using `XDG`: `$XDG_CACHE_HOME/gitui/gitui.log`
- Linux: `$HOME/.cache/gitui/gitui.log`
- Windows: `%LOCALAPPDATA%/gitui/gitui.log`

## 10. <a name="theme"></a> Color Theme <small><sup>[Top ▲](#table-of-contents)</sup></small>

![](assets/light-theme.png)

`gitui` should automatically work on both light and dark terminal themes.

However, you can customize everything to your liking: See [Themes](THEMES.md).

## 11. <a name="bindings"></a> Key Bindings <small><sup>[Top ▲](#table-of-contents)</sup></small>

The key bindings can be customized: See [Key Config](KEY_CONFIG.md) on how to set them to `vim`-like bindings.

## 12. <a name="sponsoring"></a> Sponsoring <small><sup>[Top ▲](#table-of-contents)</sup></small>

[![github](https://img.shields.io/badge/-GitHub%20Sponsors-fafbfc?logo=GitHub%20Sponsors)](https://github.com/sponsors/extrawurst)

## 13. <a name="inspiration"></a> Inspiration <small><sup>[Top ▲](#table-of-contents)</sup></small>

- [lazygit](https://github.com/jesseduffield/lazygit)
- [tig](https://github.com/jonas/tig)
- [GitUp](https://github.com/git-up/GitUp)
  - It would be nice to come up with a way to have the map view available in a terminal tool
- [git-brunch](https://github.com/andys8/git-brunch)

## 14. <a name="contributing"></a> Contributing <small><sup>[Top ▲](#table-of-contents)</sup></small>

See [CONTRIBUTING.md](CONTRIBUTING.md).

## 15. <a name="contributors"></a> Contributors <small><sup>[Top ▲](#table-of-contents)</sup></small>

Thanks goes to all the contributors that help make GitUI amazing! ❤️

Wanna become a co-maintainer? We are looking for [you](https://github.com/gitui-org/gitui/issues/2084)!

<a href="https://github.com/gitui-org/gitui/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=gitui-org/gitui" />
</a>
