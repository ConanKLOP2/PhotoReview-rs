//! C7 mutation-test additions: the survey cannot open while a file command waits, which is why a command queued
//! outside the survey never meets an open survey (`queued_source`'s `Some(None)` guard is defensive).

use crate::support;

use support::main_env::MainEnv;

const NAMES: [&str; 3] = ["a.jpg", "b.jpg", "c.jpg"];
const COPY: i32 = 1;

fn in_flight(env: &mut MainEnv) {
    env.settle_holding("everything but the file operation", &["FileAction"], |_| false);
}

#[test]
fn the_survey_does_not_open_behind_a_waiting_command_and_the_command_acts_on_the_live_photo() {
    let mut env = MainEnv::new();
    let (folder, files) = env.images("album", &NAMES);
    env.open(&folder);
    env.vm.run_action(COPY);
    in_flight(&mut env);
    env.vm.recycle();

    env.vm.open_survey();
    env.vm.toggle_survey();

    assert!(!env.vm.survey().is_open(), "a waiting command keeps the survey closed");

    env.settle();

    assert_eq!(env.bin.recycled(), [files[0].clone()]);
    assert!(!env.vm.survey().is_open());
}
