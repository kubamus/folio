//! Keeps track of whether the saved network connections answer.
//!
//! One background loop (shared by every window) checks each saved connection:
//! every thirty seconds while it works, and with growing pauses (5, 10, 20, 40
//! seconds, then a minute) while it does not, so an unreachable server is not
//! hammered. A check never blocks anything: it runs on its own thread with a
//! time limit, and at most eight can be waiting on stalled servers at once.
//!
//! Folio stores no credentials. Connecting hands the address to the operating
//! system, which asks the user for a password if it needs one and keeps it in
//! its own credential store.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use folio_core::network::{Backoff, Connection, Reachability, probe};
use gpui_kit::*;

use crate::app_state::AppState;

/// How long one check may take before the server counts as not answering.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const LOOP_INTERVAL: Duration = Duration::from_secs(1);

type Prober = Arc<dyn Fn(&Path, Duration) -> Reachability + Send + Sync>;

#[derive(Clone)]
pub(crate) struct ConnectionStatus {
    /// `None` until the first check finishes.
    pub reachability: Option<Reachability>,
    backoff: Backoff,
    next_check: Instant,
    /// The check being waited for. Only its own answer is accepted, so a
    /// slow answer that arrives after the status was reset is ignored.
    checking: Option<u64>,
}

impl ConnectionStatus {
    fn new(first_check: Instant) -> Self {
        Self {
            reachability: None,
            backoff: Backoff::default(),
            next_check: first_check,
            checking: None,
        }
    }

    /// Words for the sidebar.
    pub(crate) fn describe(&self) -> String {
        match (&self.reachability, self.checking) {
            (Some(reachability), _) => reachability.describe(),
            (None, Some(_)) => "Checking…".into(),
            (None, None) => "Not checked yet".into(),
        }
    }

    pub(crate) fn is_online(&self) -> bool {
        self.reachability
            .as_ref()
            .is_some_and(Reachability::is_online)
    }

    /// Seconds until the next automatic check when the connection is down.
    pub(crate) fn retry_in(&self) -> Option<u64> {
        (!self.is_online() && self.reachability.is_some()).then(|| {
            self.next_check
                .saturating_duration_since(Instant::now())
                .as_secs()
                + 1
        })
    }
}

/// Why a saved connection is not being checked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Suspension {
    /// The user asked to disconnect and the system is still working on it.
    Disconnecting,
    /// The user disconnected. Reading the share to see whether it answers
    /// would make the system connect again, so nothing is checked until the
    /// user connects on purpose.
    Disconnected,
}

/// One check to run on a background thread.
struct DueCheck {
    id: String,
    path: PathBuf,
    prober: Prober,
    ticket: u64,
}

pub(crate) struct NetworkService {
    statuses: HashMap<String, ConnectionStatus>,
    /// Connections that must not be checked.
    suspended: HashMap<String, Suspension>,
    /// Where macOS mounted each connected share. Windows uses the share path
    /// itself, so it needs no entry.
    mounts: HashMap<String, PathBuf>,
    prober: Prober,
    next_ticket: u64,
    monitor: Option<Task<()>>,
}

impl Global for NetworkService {}

impl NetworkService {
    fn new(prober: Prober) -> Self {
        Self {
            statuses: HashMap::new(),
            suspended: HashMap::new(),
            mounts: HashMap::new(),
            prober,
            next_ticket: 0,
            monitor: None,
        }
    }

    fn ensure(cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::new(Arc::new(probe)));
        }
    }

    /// Start the background checks once. Without a settings folder (tests,
    /// benchmarks) nothing runs on its own.
    pub(crate) fn start_monitoring(cx: &mut App) {
        Self::ensure(cx);
        if AppState::folder(cx).is_none() || cx.global::<Self>().monitor.is_some() {
            return;
        }
        let task = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(LOOP_INTERVAL).await;
                let due = cx.update(Self::take_due_checks);
                for check in due {
                    cx.spawn(async move |cx| {
                        let DueCheck {
                            id,
                            path,
                            prober,
                            ticket,
                        } = check;
                        let result = cx
                            .background_spawn(async move { prober(&path, CHECK_TIMEOUT) })
                            .await;
                        cx.update(|cx| Self::record(&id, ticket, result, cx));
                    })
                    .detach();
                }
            }
        });
        cx.global_mut::<Self>().monitor = Some(task);
    }

    /// The connections that should be checked now, marked as being checked.
    fn take_due_checks(cx: &mut App) -> Vec<DueCheck> {
        let connections: Vec<Connection> = AppState::get(cx)
            .map(|state| state.connections.items().to_vec())
            .unwrap_or_default();
        cx.global_mut::<Self>()
            .plan_checks(&connections, Instant::now())
    }

    fn plan_checks(&mut self, connections: &[Connection], now: Instant) -> Vec<DueCheck> {
        let ids: HashSet<String> = connections.iter().map(Connection::id).collect();
        self.statuses.retain(|id, _| ids.contains(id));
        self.suspended.retain(|id, _| ids.contains(id));
        let mut due = Vec::new();
        for connection in connections {
            let id = connection.id();
            if self.suspended.contains_key(&id) {
                continue;
            }
            // Not mounted yet (macOS): nothing to check, and nothing to show
            // except "Not connected".
            let Some(path) = connection.browse_path(self.mounts.get(&id).map(PathBuf::as_path))
            else {
                continue;
            };
            let status = self
                .statuses
                .entry(id.clone())
                .or_insert_with(|| ConnectionStatus::new(now));
            if status.checking.is_some() || status.next_check > now {
                continue;
            }
            self.next_ticket += 1;
            status.checking = Some(self.next_ticket);
            due.push(DueCheck {
                id,
                path,
                prober: self.prober.clone(),
                ticket: self.next_ticket,
            });
        }
        due
    }

    fn record(id: &str, ticket: u64, result: Reachability, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let changed = cx
            .global_mut::<Self>()
            .apply_result(id, ticket, result, Instant::now());
        if changed {
            cx.refresh_windows();
        }
    }

    /// Store the answer of check `ticket`. Returns whether what the sidebar
    /// shows changed. An answer for a connection that was disconnected,
    /// forgotten or reset since the check started is dropped.
    fn apply_result(&mut self, id: &str, ticket: u64, result: Reachability, now: Instant) -> bool {
        let Some(status) = self.statuses.get_mut(id) else {
            return false;
        };
        if status.checking != Some(ticket) {
            return false;
        }
        let shown_before = (status.is_online(), status.describe());
        status.backoff.record(&result);
        status.next_check = now + status.backoff.delay();
        status.checking = None;
        status.reachability = Some(result);
        shown_before != (status.is_online(), status.describe())
    }

    pub(crate) fn status(id: &str, cx: &App) -> Option<ConnectionStatus> {
        cx.try_global::<Self>()?.statuses.get(id).cloned()
    }

    /// Check `id` again as soon as possible (the user asked to retry).
    pub(crate) fn check_now(id: &str, cx: &mut App) {
        Self::ensure(cx);
        if let Some(status) = cx.global_mut::<Self>().statuses.get_mut(id) {
            status.next_check = Instant::now();
        }
    }

    /// Remember where a connected share is mounted and check it soon. The
    /// user connected on purpose, so checks resume.
    pub(crate) fn connected(id: &str, mount: PathBuf, cx: &mut App) {
        Self::ensure(cx);
        let service = cx.global_mut::<Self>();
        service.mounts.insert(id.to_owned(), mount);
        service.suspended.remove(id);
        // A new status is checked at once, and answers from before this
        // connection (which carry the old status's ticket) are dropped.
        service.statuses.remove(id);
    }

    /// The user asked to disconnect. Checks stop and answers still on their
    /// way are dropped, so nothing reads the share and reconnects it while
    /// the system disconnects. `false` when a disconnect is already running.
    pub(crate) fn begin_disconnect(id: &str, cx: &mut App) -> bool {
        Self::ensure(cx);
        cx.global_mut::<Self>().suspend(id)
    }

    fn suspend(&mut self, id: &str) -> bool {
        if self.suspended.get(id) == Some(&Suspension::Disconnecting) {
            return false;
        }
        self.suspended
            .insert(id.to_owned(), Suspension::Disconnecting);
        self.statuses.remove(id);
        true
    }

    pub(crate) fn is_disconnecting(id: &str, cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|service| service.suspended.get(id) == Some(&Suspension::Disconnecting))
    }

    /// The system disconnected the share. It stays unchecked and unmounted
    /// until the user connects again.
    pub(crate) fn disconnected(id: &str, cx: &mut App) {
        if cx.has_global::<Self>() {
            let service = cx.global_mut::<Self>();
            service.mounts.remove(id);
            service.statuses.remove(id);
            service
                .suspended
                .insert(id.to_owned(), Suspension::Disconnected);
        }
        cx.refresh_windows();
    }

    /// The system could not disconnect, so the share is still connected:
    /// keep where it is mounted and check it again.
    pub(crate) fn disconnect_failed(id: &str, cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().suspended.remove(id);
        }
        cx.refresh_windows();
    }

    /// The saved connection was removed from the list.
    pub(crate) fn forgotten(id: &str, cx: &mut App) {
        if cx.has_global::<Self>() {
            let service = cx.global_mut::<Self>();
            service.mounts.remove(id);
            service.statuses.remove(id);
            service.suspended.remove(id);
        }
        cx.refresh_windows();
    }

    pub(crate) fn mount_of(id: &str, cx: &App) -> Option<PathBuf> {
        cx.try_global::<Self>()?.mounts.get(id).cloned()
    }

    /// Replace the check and answer a connection as the tests need.
    #[cfg(test)]
    pub(crate) fn install_for_test(
        prober: impl Fn(&Path, Duration) -> Reachability + Send + Sync + 'static,
        cx: &mut App,
    ) {
        cx.set_global(Self::new(Arc::new(prober)));
    }

    /// Run one round of checks now, without the timer. Tests only.
    #[cfg(test)]
    pub(crate) fn check_all_now(cx: &mut App) -> Task<()> {
        let due = Self::take_due_checks(cx);
        cx.spawn(async move |cx| {
            for check in due {
                let result = cx
                    .background_spawn(async move { (check.prober)(&check.path, CHECK_TIMEOUT) })
                    .await;
                cx.update(|cx| Self::record(&check.id, check.ticket, result, cx));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    // Named imports: a glob would bring in gpui's `test` attribute.
    use std::{
        path::PathBuf,
        sync::Arc,
        time::{Duration, Instant},
    };

    use folio_core::network::{Connection, Reachability};

    use super::{NetworkService, Suspension};

    fn nas() -> Connection {
        Connection::parse(r"\\nas.example\photos").unwrap()
    }

    fn service_with_mount(connection: &Connection) -> NetworkService {
        let mut service = NetworkService::new(Arc::new(|_, _| Reachability::TimedOut));
        // macOS needs the mount point to know what to check; Windows ignores it.
        service
            .mounts
            .insert(connection.id(), PathBuf::from("/Volumes/photos"));
        service
    }

    fn online() -> Reachability {
        Reachability::Online {
            latency: Duration::ZERO,
        }
    }

    #[test]
    fn a_disconnected_share_is_never_checked_again_until_the_user_reconnects() {
        let connection = nas();
        let id = connection.id();
        let mut service = service_with_mount(&connection);
        let now = Instant::now();

        let in_flight = service.plan_checks(std::slice::from_ref(&connection), now);
        assert_eq!(in_flight.len(), 1);

        // The user disconnects while a check is on its way.
        assert!(service.suspend(&id));
        assert!(!service.suspend(&id), "a second click does nothing");
        assert!(!service.apply_result(&id, in_flight[0].ticket, online(), now));
        assert!(!service.statuses.contains_key(&id));

        let later = now + Duration::from_secs(600);
        assert!(
            service
                .plan_checks(std::slice::from_ref(&connection), later)
                .is_empty()
        );
        service
            .suspended
            .insert(id.clone(), Suspension::Disconnected);
        assert!(
            service
                .plan_checks(std::slice::from_ref(&connection), later)
                .is_empty()
        );

        // Connecting on purpose resumes the checks.
        service.suspended.remove(&id);
        assert_eq!(
            service
                .plan_checks(std::slice::from_ref(&connection), later)
                .len(),
            1
        );
    }

    #[test]
    fn a_share_that_could_not_be_disconnected_stays_known_and_is_checked_again() {
        let connection = nas();
        let id = connection.id();
        let mut service = service_with_mount(&connection);
        let now = Instant::now();
        let check = service.plan_checks(std::slice::from_ref(&connection), now);
        assert!(service.apply_result(&id, check[0].ticket, online(), now));

        assert!(service.suspend(&id));
        // Windows refused: files are open. Nothing was disconnected.
        service.suspended.remove(&id);

        assert!(service.mounts.contains_key(&id), "the mount point is kept");
        let later = now + Duration::from_secs(1);
        assert_eq!(
            service
                .plan_checks(std::slice::from_ref(&connection), later)
                .len(),
            1
        );
    }

    #[test]
    fn only_the_latest_check_of_a_connection_can_change_its_status() {
        let connection = nas();
        let id = connection.id();
        let mut service = service_with_mount(&connection);
        let now = Instant::now();
        let first = service.plan_checks(std::slice::from_ref(&connection), now);

        // The connection is reset (reconnected) and checked again.
        service.statuses.remove(&id);
        let second = service.plan_checks(std::slice::from_ref(&connection), now);
        assert_ne!(first[0].ticket, second[0].ticket);

        assert!(!service.apply_result(&id, first[0].ticket, online(), now));
        assert!(service.statuses[&id].reachability.is_none());
        assert!(service.apply_result(&id, second[0].ticket, online(), now));
        assert!(service.statuses[&id].is_online());
        // The same answer again changes nothing on screen.
        let repeated = service.plan_checks(
            std::slice::from_ref(&connection),
            now + Duration::from_secs(31),
        );
        assert!(!service.apply_result(&id, repeated[0].ticket, online(), now));
    }

    #[test]
    fn forgotten_connections_leave_nothing_behind() {
        let connection = nas();
        let mut service = service_with_mount(&connection);
        let now = Instant::now();
        service.plan_checks(std::slice::from_ref(&connection), now);
        service.suspend(&connection.id());
        // The list no longer holds the connection.
        assert!(service.plan_checks(&[], now).is_empty());
        assert!(service.statuses.is_empty());
        assert!(service.suspended.is_empty());
    }
}
