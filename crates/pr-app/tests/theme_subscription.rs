//! Rust-only: unsubscribing must not run a handler's destructor while the registry lock is held. Own test binary (global handler list).

use std::sync::mpsc;

use pr_app::theme;

#[test]
fn dropping_a_subscription_whose_handler_owns_another_subscription_does_not_deadlock() {
    let inner = theme::on_changed(|| {});
    let outer = theme::on_changed(move || {
        let _keep = &inner;
    });
    assert_eq!(theme::changed_handler_count(), 2);

    // Run the drop on its own thread: the old code never returned from it, so the test fails by timeout of the receive instead of hanging.
    let (done_tx, done_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        drop(outer);
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the nested unsubscribe finished");
    worker.join().expect("worker thread");
    assert_eq!(theme::changed_handler_count(), 0, "both handlers are gone");
}
