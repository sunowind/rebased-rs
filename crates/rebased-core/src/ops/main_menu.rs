//! The structured Git menu model (port of the reference
//! `src/features/ops/mainMenu.ts`): the shared definitions for the native
//! macOS MenuBar and the Branches popup "Search for actions".
//!
//! The commands keep the vendor command ids; the host maps them onto the
//! RPC scopes. Submenus are plain data — the host renders them.

use rebased_types::OngoingOperation;

/// One entry of a menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    /// A runnable command.
    Item {
        label: String,
        /// Vendor command id (e.g. `ideagittool.push`).
        command: String,
        icon: Option<String>,
        /// Platform-rendered shortcut text (already mac-formatted).
        shortcut: Option<String>,
        /// Explicit root argument (the command runs on one repository).
        root: Option<String>,
    },
    /// A nested submenu.
    Submenu {
        label: String,
        children: Vec<MenuEntry>,
    },
    /// A labeled or plain separator.
    Separator { label: Option<String> },
}

fn item(label: &str, command: &str) -> MenuEntry {
    MenuEntry::Item {
        label: label.to_string(),
        command: command.to_string(),
        icon: None,
        shortcut: None,
        root: None,
    }
}

fn item_icon(label: &str, command: &str, icon: &str) -> MenuEntry {
    MenuEntry::Item {
        label: label.to_string(),
        command: command.to_string(),
        icon: Some(icon.to_string()),
        shortcut: None,
        root: None,
    }
}

fn item_shortcut(label: &str, command: &str, keys: &str, mac: bool) -> MenuEntry {
    MenuEntry::Item {
        label: label.to_string(),
        command: command.to_string(),
        icon: None,
        shortcut: Some(crate::ops::branches::shortcut(keys, mac)),
        root: None,
    }
}

fn item_root(label: &str, command: &str, root: Option<&str>) -> MenuEntry {
    MenuEntry::Item {
        label: label.to_string(),
        command: command.to_string(),
        icon: None,
        shortcut: None,
        root: root.map(str::to_string),
    }
}

fn sep() -> MenuEntry {
    MenuEntry::Separator { label: None }
}

fn sep_label(label: &str) -> MenuEntry {
    MenuEntry::Separator {
        label: Some(label.to_string()),
    }
}

fn submenu(label: &str, children: Vec<MenuEntry>) -> MenuEntry {
    MenuEntry::Submenu {
        label: label.to_string(),
        children,
    }
}

/// State the menu depends on.
#[derive(Debug, Clone)]
pub struct MenuContext {
    /// Ongoing operation of the repository.
    pub operation: OngoingOperation,
    /// The repository is a shallow clone ("Unshallow repository" shows).
    pub shallow: bool,
    /// Unmerged files exist ("Resolve Conflicts…" shows).
    pub has_conflicts: bool,
    /// Root of the repository commands run on (menus without one are
    /// global).
    pub root: Option<String>,
    /// Render shortcuts with macOS symbols.
    pub mac: bool,
}

impl Default for MenuContext {
    fn default() -> MenuContext {
        MenuContext {
            operation: OngoingOperation::None,
            shallow: false,
            has_conflicts: false,
            root: None,
            mac: false,
        }
    }
}

/// Git.FileActions: the "Current File" submenu.
pub fn file_actions(ctx: &MenuContext) -> Vec<MenuEntry> {
    let _ = ctx;
    vec![
        item("Commit File", "ideagittool.commitFile"),
        item_icon("Add", "ideagittool.addToVcs", "general/add"),
        item("Add to .gitignore", "ideagittool.addToGitignore"),
        sep(),
        item("Annotate with Git Blame", "ideagittool.annotate"),
        item_icon("Compare with Same Repository Version", "ideagittool.showLocalDiff", "vcs/diff"),
        item("Compare with Revision…", "ideagittool.compareWithRevision"),
        item("Compare with Branch or Tag…", "ideagittool.compareWithBranch"),
        item_icon("Show History", "ideagittool.showFileHistory", "general/history"),
        item("Show History for Selection…", "ideagittool.showHistoryForSelection"),
    ]
}

/// Git.MainMenu in IdeaGitTool order (state dependent items are hidden when
/// not applicable).
pub fn main_menu_items(ctx: &MenuContext) -> Vec<MenuEntry> {
    let mac = ctx.mac;
    let root = ctx.root.as_deref();
    let mut items = vec![
        item_shortcut("Commit…", "ideagittool.commit", "Ctrl+K", mac),
        item_shortcut("Push…", "ideagittool.push", "Ctrl+Shift+K", mac),
        item_shortcut("Update Project", "ideagittool.updateProject", "Ctrl+T", mac),
        item_root("Pull…", "ideagittool.pull", root),
        item("Fetch", "ideagittool.fetch"),
    ];
    if ctx.shallow {
        items.push(item_root("Unshallow repository", "ideagittool.unshallow", root));
    }
    items.push(sep());
    items.push(item_root("Merge…", "ideagittool.merge", root));
    if ctx.operation == OngoingOperation::Merge {
        items.push(item_root("Commit merge", "ideagittool.continueOperation", root));
        items.push(item_root("Abort Merge", "ideagittool.abortOperation", root));
    }
    items.push(item_root("Rebase…", "ideagittool.rebase", root));
    if ctx.operation == OngoingOperation::Rebase {
        items.push(submenu(
            "Rebase",
            vec![
                item_root("Abort Rebase", "ideagittool.abortOperation", root),
                item_root("Continue Rebase", "ideagittool.continueOperation", root),
                item_root("Skip Commit", "ideagittool.skipCommit", root),
            ],
        ));
    }
    items.push(item_root("Resolve Conflicts…", "ideagittool.resolveConflicts", root));
    items.push(sep());
    items.push(item_shortcut("Branches…", "ideagittool.branches", "Ctrl+Shift+`", mac));
    items.push(item_shortcut("New Branch…", "ideagittool.createBranch", "Ctrl+Alt+N", mac));
    items.push(item_root("New Tag…", "ideagittool.createTag", root));
    items.push(item_root("Reset HEAD…", "ideagittool.resetHead", root));
    items.push(sep());
    items.push(item_root("New Worktree…", "ideagittool.worktrees.create", root));
    items.push(item("Worktrees…", "ideagittool.worktrees.show"));
    items.push(sep());
    items.push(item("Show Git Log", "ideagittool.showLog"));
    items.push(submenu(
        "Patch",
        vec![
            item("Create Patch from Local Changes…", "ideagittool.createPatch"),
            item("Apply Patch…", "ideagittool.applyPatch"),
            item("Apply Patch from Clipboard…", "ideagittool.applyPatchFromClipboard"),
        ],
    ));
    items.push(submenu(
        "Uncommitted Changes",
        vec![
            item("Shelve Changes…", "ideagittool.shelve"),
            item("Show Shelf", "ideagittool.showShelf"),
            item("Show Git Stash", "ideagittool.showStashes"),
            item_root("Stash Changes…", "ideagittool.stash", root),
            item_root("Unstash Changes…", "ideagittool.unstash", root),
            item_shortcut("Rollback…", "ideagittool.rollback", "Ctrl+Alt+Z", mac),
        ],
    ));
    items.push(submenu("Current File", file_actions(ctx)));
    items.push(sep());
    items.push(item_root("Manage Remotes…", "ideagittool.remotes", root));
    items.push(item("Clone…", "ideagittool.clone"));
    items.push(sep());
    items.push(MenuEntry::Item {
        label: "VCS Operations Popup…".to_string(),
        command: "ideagittool.vcsOperationsPopup".to_string(),
        icon: None,
        // The mac binding is the physical Ctrl+V, shown with the ⌃ glyph.
        shortcut: Some(if mac { "⌃V".to_string() } else { "Alt+`".to_string() }),
        root: None,
    });
    if ctx.operation == OngoingOperation::Revert {
        items.push(sep());
        items.push(item_root("Abort Revert", "ideagittool.abortOperation", root));
    }
    if ctx.operation == OngoingOperation::CherryPick {
        items.push(sep());
        items.push(item_root("Continue Cherry-Pick", "ideagittool.continueOperation", root));
        items.push(item_root("Abort Cherry-Pick", "ideagittool.abortOperation", root));
    }
    items
}

/// VCS Operations Popup (Alt+`): GitQuickListContentProvider items.
pub fn quick_list_items(ctx: &MenuContext) -> Vec<MenuEntry> {
    let mac = ctx.mac;
    let root = ctx.root.as_deref();
    let mut items = vec![
        sep_label("Git"),
        item_shortcut("Commit…", "ideagittool.commit", "Ctrl+K", mac),
        item_shortcut("Branches…", "ideagittool.branches", "Ctrl+Shift+`", mac),
        item_shortcut("Push…", "ideagittool.push", "Ctrl+Shift+K", mac),
        item_root("Stash Changes…", "ideagittool.stash", root),
        item_root("Unstash Changes…", "ideagittool.unstash", root),
        sep(),
        item("Add to VCS", "ideagittool.addToVcs"),
        item_root("Copy Current Branch Name", "ideagittool.copyBranchName", root),
    ];
    if ctx.has_conflicts {
        items.push(item_root("Resolve Conflicts…", "ideagittool.resolveConflicts", root));
    }
    if ctx.shallow {
        items.push(item_root("Unshallow repository", "ideagittool.unshallow", root));
    }
    items.push(sep());
    items.push(item_shortcut("Rollback…", "ideagittool.rollback", "Ctrl+Alt+Z", mac));
    items.push(sep());
    items.push(item("Show History", "ideagittool.showFileHistory"));
    items.push(item("Annotate", "ideagittool.annotate"));
    items.push(item_icon("Compare with Same Repository Version", "ideagittool.showLocalDiff", "vcs/diff"));
    items.push(sep());
    items.push(submenu("Git", main_menu_items(ctx)));
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(items: &[MenuEntry]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => label.clone(),
                MenuEntry::Separator { label: Some(l) } => l.clone(),
                MenuEntry::Separator { label: None } => "—".to_string(),
            })
            .collect()
    }

    #[test]
    fn main_menu_state_dependent_items() {
        let plain = main_menu_items(&MenuContext {
            mac: false,
            ..Default::default()
        });
        let plain_labels = labels(&plain);
        assert_eq!(plain_labels[0], "Commit…");
        assert!(plain_labels.contains(&"Merge…".to_string()));
        assert!(!plain_labels.contains(&"Abort Merge".to_string()));
        assert!(!plain_labels.contains(&"Unshallow repository".to_string()));
        assert!(plain_labels.contains(&"VCS Operations Popup…".to_string()));

        // A merge in progress adds Commit merge / Abort Merge.
        let merging = labels(&main_menu_items(&MenuContext {
            operation: OngoingOperation::Merge,
            ..Default::default()
        }));
        assert!(merging.contains(&"Commit merge".to_string()));
        assert!(merging.contains(&"Abort Merge".to_string()));

        // A rebase nests Abort / Continue / Skip under "Rebase".
        let rebasing = main_menu_items(&MenuContext {
            operation: OngoingOperation::Rebase,
            ..Default::default()
        });
        let submenu = rebasing
            .iter()
            .find_map(|e| match e {
                MenuEntry::Submenu { label, children } if label == "Rebase" => Some(children),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            labels(submenu),
            vec!["Abort Rebase", "Continue Rebase", "Skip Commit"]
        );

        // Cherry-pick appends its controls at the end.
        let picking = labels(&main_menu_items(&MenuContext {
            operation: OngoingOperation::CherryPick,
            ..Default::default()
        }));
        assert!(picking.contains(&"Continue Cherry-Pick".to_string()));

        // Shallow + conflicts in the quick list.
        let quick = quick_list_items(&MenuContext {
            shallow: true,
            has_conflicts: true,
            ..Default::default()
        });
        let quick_labels = labels(&quick);
        assert!(quick_labels.contains(&"Resolve Conflicts…".to_string()));
        assert!(quick_labels.contains(&"Unshallow repository".to_string()));
        assert_eq!(quick_labels[0], "Git");
    }

    #[test]
    fn mac_shortcuts_render_with_glyphs() {
        let items = main_menu_items(&MenuContext {
            mac: true,
            ..Default::default()
        });
        let commit = items.iter().find_map(|e| match e {
            MenuEntry::Item { label, shortcut, .. } if label == "Commit…" => shortcut.clone(),
            _ => None,
        });
        assert_eq!(commit.as_deref(), Some("⌘K"));
    }
}
