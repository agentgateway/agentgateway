use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Wake, Waker};

use agent_xds::{Handler, XdsResource};
use futures::FutureExt;

use super::*;

const SERVICE: &str = "ns/svc";

fn updater() -> StoreUpdater {
	StoreUpdater::new(Arc::new(RwLock::new(Store::new())))
}

fn xds(name: &str, r#type: Option<XdsType>) -> XdsUpdate<XdsAddress> {
	XdsUpdate::Update(XdsResource {
		name: name.into(),
		resource: XdsAddress { r#type },
	})
}

fn xds_service() -> XdsUpdate<XdsAddress> {
	let service = XdsService {
		name: "svc".into(),
		namespace: "ns".into(),
		hostname: "svc".into(),
		..Default::default()
	};
	xds(SERVICE, Some(XdsType::Service(service)))
}

fn local_workload(service: &str) -> LocalWorkload {
	LocalWorkload {
		workload: Workload {
			uid: service.into(),
			..Default::default()
		},
		services: HashMap::from([(service.into(), HashMap::from([(80, 8080)]))]),
	}
}

fn signals(updater: &StoreUpdater, write: impl FnOnce()) -> bool {
	let changes = updater.read().subscribe_changes();
	assert!(!changes.has_changed().unwrap());
	write();
	changes.has_changed().unwrap()
}

#[test]
fn xds_updates_signal_change() {
	let updater = updater();
	let handle = |updates: Vec<XdsUpdate<XdsAddress>>| {
		let mut updates = updates.into_iter();
		updater.handle(Box::new(&mut updates))
	};
	assert!(signals(&updater, || handle(vec![xds_service()]).unwrap()));
	let remove = XdsUpdate::Remove(SERVICE.into());
	assert!(signals(&updater, || handle(vec![remove]).unwrap()));
	assert!(signals(&updater, || {
		handle(vec![xds_service(), xds("bad", None)]).expect_err("no address type");
	}));
	assert_eq!(updater.dump().services.len(), 1);
}

#[test]
fn local_sync_signals_change() {
	let updater = updater();
	let sync = |workloads| updater.sync_local(vec![], workloads, Default::default());
	assert!(signals(&updater, || {
		sync(vec![local_workload(SERVICE)]).unwrap();
	}));
	assert!(signals(&updater, || {
		sync(vec![local_workload("ns/other"), local_workload("invalid")]).expect_err("no namespace");
	}));
	assert_eq!(updater.dump().workloads.len(), 3);
}

#[test]
fn rebucket_signals_change() {
	let updater = updater();
	updater.read().self_workload.set(Workload::default());
	assert!(signals(&updater, || updater.read().rebucket_all()));
}

struct ReadOnWake {
	state: Arc<RwLock<Store>>,
	woken: AtomicUsize,
	readable: AtomicUsize,
}

impl Wake for ReadOnWake {
	fn wake(self: Arc<Self>) {
		self.woken.fetch_add(1, Ordering::SeqCst);
		if self.state.try_read().is_ok() {
			self.readable.fetch_add(1, Ordering::SeqCst);
		}
	}
}

#[test]
fn writers_signal_after_releasing_lock() {
	let updater = updater();
	let assert_readable = |write: &dyn Fn()| {
		let probe = Arc::new(ReadOnWake {
			state: updater.state.clone(),
			woken: AtomicUsize::new(0),
			readable: AtomicUsize::new(0),
		});
		let waker = Waker::from(probe.clone());
		let mut changes = updater.read().subscribe_changes();
		let mut changed = Box::pin(changes.changed());
		let mut cx = Context::from_waker(&waker);
		assert!(changed.poll_unpin(&mut cx).is_pending());
		write();
		assert_eq!(probe.woken.load(Ordering::SeqCst), 1);
		assert_eq!(probe.readable.load(Ordering::SeqCst), 1);
	};
	let sync = |workload| updater.sync_local(vec![], vec![workload], Default::default());
	let handle = |update| updater.handle(Box::new(&mut std::iter::once(update)));
	assert_readable(&|| {
		sync(local_workload(SERVICE)).unwrap();
	});
	assert_readable(&|| {
		sync(local_workload("invalid")).expect_err("no namespace");
	});
	assert_readable(&|| handle(xds_service()).unwrap());
	assert_readable(&|| {
		handle(xds("bad", None)).expect_err("no address type");
	});
}
