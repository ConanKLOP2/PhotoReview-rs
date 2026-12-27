//! Stacks follow the files the app moves and renames, and their Undo: the real file actions and stack store under a
//! `TempRoot`, a fake Recycle Bin. Rust-only, no C# counterpart.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::stacks::StackStore;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_test_support::LogLevel;
use support::main_env::MainEnv;

/// The configured actions of `MainEnv`.
const MOVE_ACTION: i32 = 0;
const COPY_ACTION: i32 = 1;

/// The stack of every test: all three photos, `a.jpg` on top and on screen.
const STACKED: [&str; 3] = ["album/a.jpg", "album/b.jpg", "album/c.jpg"];

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    paths: Vec<String>,
    store: Arc<StackStore>,
    file: PathBuf,
}

impl Rig {
    fn new() -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let file = env.root.join("data").join("stacks.json");
        let store = Arc::new(StackStore::new(Arc::new(PhysicalFileSystem), file.clone()));
        env.vm.set_stack_store(Arc::clone(&store));
        let (folder, _) = env.images("album", &["a.jpg", "b.jpg", "c.jpg"]);
        env.open(&folder);
        let paths = env.vm.catalog().paths().to_vec();
        assert!(store.group(&paths, true).expect("group"));
        Self {
            env,
            paths,
            store,
            file,
        }
    }

    fn run(&mut self, action: i32) {
        self.env.vm.run_action(action);
        self.env.settle();
    }

    fn undo(&mut self) {
        self.env.vm.undo();
        self.env.settle();
    }

    /// The only stack, each member as `folder/name`.
    fn stacked(&self) -> Vec<String> {
        let stacks = self.store.load().expect("load");
        assert_eq!(stacks.len(), 1, "{stacks:?}");
        assert!(stacks[0].collapsed);
        stacks[0].members.iter().map(|member| tail(member)).collect()
    }
}

fn tail(path: &str) -> String {
    let folder = Path::new(path).parent().map(|folder| folder.to_string_lossy());
    format!(
        "{}/{}",
        MainEnv::leaf(folder.as_deref().unwrap_or_default()),
        MainEnv::leaf(path)
    )
}

#[test]
fn a_move_takes_the_member_along_and_its_undo_brings_it_back() {
    let mut rig = Rig::new();

    rig.run(MOVE_ACTION);

    assert!(!Path::new(&rig.paths[0]).exists(), "moved");
    assert_eq!(rig.stacked(), ["Sorted/a.jpg", "album/b.jpg", "album/c.jpg"]);

    rig.undo();

    assert_eq!(rig.stacked(), STACKED);
}

#[test]
fn a_batch_move_takes_its_members_along_and_its_undo_brings_them_back() {
    let mut rig = Rig::new();
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.select_photo(&rig.paths[1], epoch, SelectKind::Range);
    rig.env.settle();
    assert_eq!(rig.env.vm.selected_count(), 2);

    rig.run(MOVE_ACTION);

    assert_eq!(rig.stacked(), ["Sorted/a.jpg", "Sorted/b.jpg", "album/c.jpg"]);

    rig.undo();

    assert_eq!(rig.stacked(), STACKED);
}

#[test]
fn a_rename_takes_the_member_along_and_its_undo_brings_it_back() {
    let mut rig = Rig::new();

    rig.env.vm.rename_current("z");
    rig.env.settle();

    assert_eq!(rig.stacked(), ["album/z.jpg", "album/b.jpg", "album/c.jpg"]);

    rig.undo();

    assert_eq!(rig.stacked(), STACKED);
}

#[test]
fn a_recycled_member_stays_so_that_its_undo_restores_the_stack() {
    let mut rig = Rig::new();

    rig.env.vm.recycle();
    rig.env.settle();

    assert!(!Path::new(&rig.paths[0]).exists(), "recycled");
    assert_eq!(rig.stacked(), STACKED);

    rig.undo();

    assert!(Path::new(&rig.paths[0]).exists(), "restored");
    assert_eq!(rig.stacked(), STACKED);
}

#[test]
fn a_copy_and_its_undo_leave_the_stack_alone() {
    let mut rig = Rig::new();
    let before = std::fs::read(&rig.file).expect("stacks.json");

    rig.run(COPY_ACTION);
    rig.undo();

    assert_eq!(std::fs::read(&rig.file).expect("stacks.json"), before);
}

#[test]
fn a_store_that_cannot_follow_is_told_and_the_file_still_moves() {
    let mut rig = Rig::new();
    // A folder where the lock file goes: the store is there and can be neither read nor written.
    let mut lock = rig.file.clone().into_os_string();
    lock.push(".lock");
    let lock = PathBuf::from(lock);
    std::fs::remove_file(&lock).expect("lock file");
    std::fs::create_dir(&lock).expect("block the lock");

    rig.run(MOVE_ACTION);

    assert!(!Path::new(&rig.paths[0]).exists(), "moved");
    let status = rig.env.vm.status_text();
    assert!(status.contains("The stacks did not follow the file"), "{status}");
    assert!(
        rig.env
            .log
            .contains(LogLevel::Error, "Stacks did not follow a moved file")
    );
}

#[test]
fn a_damaged_or_newer_file_is_only_logged_and_the_file_still_moves() {
    for content in [&b"x"[..], br#"{"version":2,"stacks":[]}"#] {
        let mut rig = Rig::new();
        std::fs::write(&rig.file, content).expect("stacks.json");

        rig.run(MOVE_ACTION);

        assert!(!Path::new(&rig.paths[0]).exists(), "moved");
        let status = rig.env.vm.status_text();
        assert!(!status.contains("The stacks did not follow the file"), "{status}");
        assert!(
            rig.env
                .log
                .contains(LogLevel::Error, "Stacks did not follow a moved file")
        );
        assert_eq!(std::fs::read(&rig.file).expect("stacks.json"), content);
    }
}
