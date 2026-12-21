//! One-shot barriers for the two real physical producer paths. Unique scopes
//! and run IDs isolate these hooks from every other publication.
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use tokio::sync::Notify;

#[derive(Default)]
pub(crate) struct Pause {
    entered: Notify,
    released: Mutex<bool>,
    wake_blocking: Condvar,
    wake_async: Notify,
}
impl Pause {
    pub(crate) async fn entered(&self) {
        self.entered.notified().await
    }
    pub(crate) fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake_blocking.notify_all();
        self.wake_async.notify_one();
    }
    pub(crate) fn block(&self) {
        self.entered.notify_one();
        let _released = self
            .wake_blocking
            .wait_while(self.released.lock().unwrap(), |ready| !*ready)
            .unwrap();
    }
    pub(crate) async fn suspend(&self) {
        self.entered.notify_one();
        self.wake_async.notified().await;
    }
}
fn registry() -> &'static Mutex<BTreeMap<String, Arc<Pause>>> {
    static REG: OnceLock<Mutex<BTreeMap<String, Arc<Pause>>>> = OnceLock::new();
    REG.get_or_init(Default::default)
}
pub(crate) fn on(key: String) -> Arc<Pause> {
    let gate = Arc::new(Pause::default());
    registry().lock().unwrap().insert(key, gate.clone());
    gate
}
pub(crate) fn take(key: &str) -> Option<Arc<Pause>> {
    registry().lock().unwrap().remove(key)
}
