use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{DateTime, Datelike, Days, Local, NaiveDate, NaiveTime, TimeZone, Timelike};
use dirstat_scan::db::Database;
use dirstat_scan::models::ScanSchedule;
use dirstat_scan::scanner::Scanner;
use tokio::sync::watch;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScheduledRunOutcome {
    pub dedupe_groups: Option<u64>,
    pub dedupe_reclaimable_bytes: Option<u64>,
    pub dedupe_at: Option<String>,
    pub dedupe_note: String,
}

pub type RunScanFuture = Pin<Box<dyn Future<Output = Result<ScheduledRunOutcome, String>> + Send>>;
pub type RunScanFn = Arc<dyn Fn(ScanSchedule) -> RunScanFuture + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerError {
    AlreadyRunning,
    NotFound(String),
    Internal(String),
}

struct ResetRunning(Arc<AtomicBool>);
impl Drop for ResetRunning {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct Scheduler {
    db: Arc<Database>,
    scanner: Arc<Scanner>,
    run_scan: RunScanFn,
    running: Arc<AtomicBool>,
    check_interval: Duration,
}

impl Scheduler {
    pub fn new(db: Arc<Database>, scanner: Arc<Scanner>, run_scan: RunScanFn) -> Arc<Self> {
        Self::recover_interrupted_schedules(&db);
        Arc::new(Self {
            db,
            scanner,
            run_scan,
            running: Arc::new(AtomicBool::new(false)),
            check_interval: Duration::from_secs(30),
        })
    }

    /// Resets any schedule rows left in `last_status = "running"` from a prior crash/restart.
    pub fn recover_interrupted_schedules(db: &Database) {
        let Ok(schedules) = db.list_schedules() else {
            return;
        };
        for mut sched in schedules {
            if sched.last_status == "running" {
                sched.last_status = "interrupted".to_string();
                if sched.last_error.is_empty() {
                    sched.last_error = "Interrupted by server restart".to_string();
                }
                let _ = db.save_schedule(&mut sched);
            }
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn start(self: &Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        let sched = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(sched.check_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip immediate first tick at t=0, matching Go time.NewTicker behavior.
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        sched.tick(Local::now()).await;
                    }
                }
            }
        });
    }

    pub async fn tick(&self, now: DateTime<Local>) {
        if self.scanner.is_active() || self.running.load(Ordering::Acquire) {
            return;
        }

        let db = Arc::clone(&self.db);
        let schedules = match tokio::task::spawn_blocking(move || db.list_schedules()).await {
            Ok(Ok(list)) => list,
            Ok(Err(e)) => {
                eprintln!("[Scheduler] Failed listing schedules: {e}");
                return;
            }
            Err(e) => {
                eprintln!("[Scheduler] Task join error: {e}");
                return;
            }
        };

        for mut sched in schedules {
            if !sched.enabled {
                continue;
            }
            let next_run = sched
                .next_run_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Local));

            let Some(next_dt) = next_run else {
                sched.next_run_at = Some(compute_next_run(&sched, now).to_rfc3339());
                let db = Arc::clone(&self.db);
                let _ = tokio::task::spawn_blocking(move || db.save_schedule(&mut sched)).await;
                continue;
            };

            if now >= next_dt {
                self.execute_schedule(sched).await;
                return;
            }
        }
    }

    pub async fn trigger_now(self: &Arc<Self>, id: &str) -> Result<(), TriggerError> {
        let db = Arc::clone(&self.db);
        let id_owned = id.to_string();
        let sched = tokio::task::spawn_blocking(move || db.get_schedule(&id_owned))
            .await
            .map_err(|e| TriggerError::Internal(e.to_string()))?
            .map_err(|e| TriggerError::NotFound(e.to_string()))?;

        if self
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(TriggerError::AlreadyRunning);
        }
        let guard = ResetRunning(Arc::clone(&self.running));

        let this = Arc::clone(self);
        tokio::spawn(async move {
            this.execute_schedule_with_guard(sched, guard).await;
        });
        Ok(())
    }

    async fn execute_schedule(&self, sched: ScanSchedule) {
        if self
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard = ResetRunning(Arc::clone(&self.running));
        self.execute_schedule_with_guard(sched, guard).await;
    }

    async fn execute_schedule_with_guard(&self, mut sched: ScanSchedule, _guard: ResetRunning) {
        let started = Local::now();
        sched.last_status = "running".to_string();
        sched.last_error.clear();
        {
            let db = Arc::clone(&self.db);
            let mut running_sched = sched.clone();
            let _ = tokio::task::spawn_blocking(move || db.save_schedule(&mut running_sched)).await;
        }

        let scan_res = (self.run_scan)(sched.clone()).await;
        let finished = Local::now();

        let db = Arc::clone(&self.db);
        let sched_id = sched.id.clone();
        let path_for_log = sched.path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let Ok(mut current) = db.get_schedule(&sched_id) else {
                return;
            };
            current.last_run_at = Some(finished.to_rfc3339());
            current.next_run_at = if current.enabled {
                Some(compute_next_run(&current, finished).to_rfc3339())
            } else {
                None
            };
            match scan_res {
                Ok(outcome) => {
                    current.last_status = "ok".to_string();
                    current.last_error.clear();
                    if outcome.dedupe_groups.is_some() {
                        current.last_dedupe_groups = outcome.dedupe_groups;
                    }
                    if outcome.dedupe_reclaimable_bytes.is_some() {
                        current.last_dedupe_reclaimable_bytes = outcome.dedupe_reclaimable_bytes;
                    }
                    if outcome.dedupe_at.is_some() {
                        current.last_dedupe_at = outcome.dedupe_at;
                    }
                    current.last_dedupe_note = outcome.dedupe_note;
                    eprintln!(
                        "[Scheduler] Scheduled scan for {} completed (started {})",
                        path_for_log,
                        started.to_rfc3339()
                    );
                }
                Err(err) => {
                    current.last_status = "error".to_string();
                    current.last_error = err.clone();
                    eprintln!("[Scheduler] Scheduled scan for {path_for_log} failed: {err}");
                }
            }
            let _ = db.save_schedule(&mut current);
        })
        .await;
    }
}

pub fn compute_next_run(s: &ScanSchedule, from: DateTime<Local>) -> DateTime<Local> {
    let hour = s.hour.clamp(0, 23) as u32;
    let minute = s.minute.clamp(0, 59) as u32;
    let target_weekday = s.weekday.clamp(0, 6) as u32;

    match s.frequency.as_str() {
        "hourly" => {
            let mut cand = resolve_local_datetime(from.date_naive(), from.hour(), minute, from);
            if cand <= from {
                cand += chrono::TimeDelta::hours(1);
            }
            cand
        }
        "weekly" => {
            let from_wd = from.weekday().num_days_from_sunday();
            let days_ahead = (target_weekday + 7 - from_wd) % 7;
            let target_date = from
                .date_naive()
                .checked_add_days(Days::new(u64::from(days_ahead)))
                .unwrap_or_else(|| from.date_naive());
            let mut cand = resolve_local_datetime(target_date, hour, minute, from);
            if cand <= from {
                let next_date = target_date
                    .checked_add_days(Days::new(7))
                    .unwrap_or(target_date);
                cand = resolve_local_datetime(next_date, hour, minute, from);
            }
            cand
        }
        _ => {
            let mut cand = resolve_local_datetime(from.date_naive(), hour, minute, from);
            if cand <= from {
                let next_date = from
                    .date_naive()
                    .checked_add_days(Days::new(1))
                    .unwrap_or_else(|| from.date_naive());
                cand = resolve_local_datetime(next_date, hour, minute, from);
            }
            cand
        }
    }
}

fn resolve_local_datetime(
    date: NaiveDate,
    hour: u32,
    minute: u32,
    fallback: DateTime<Local>,
) -> DateTime<Local> {
    resolve_datetime_in_tz(&Local, date, hour, minute, fallback)
}

fn resolve_datetime_in_tz<Tz: TimeZone>(
    tz: &Tz,
    date: NaiveDate,
    hour: u32,
    minute: u32,
    fallback: DateTime<Tz>,
) -> DateTime<Tz> {
    let Some(time) = NaiveTime::from_hms_opt(hour, minute, 0) else {
        return fallback + chrono::TimeDelta::hours(1);
    };
    let base = date.and_time(time);
    if let Some(dt) = tz.from_local_datetime(&base).earliest() {
        return dt;
    }
    // Spring-forward DST gap: advance minute-by-minute (up to 4h) to the next valid local minute.
    for mins in 1..=240i64 {
        if let Some(cand) = base.checked_add_signed(chrono::TimeDelta::minutes(mins))
            && let Some(dt) = tz.from_local_datetime(&cand).earliest()
        {
            return dt;
        }
    }
    fallback + chrono::TimeDelta::hours(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, MappedLocalTime, NaiveDateTime};
    use dirstat_scan::platform::RealPlatform;
    use tempfile::TempDir;

    #[derive(Clone, Copy)]
    struct MockSpringForwardTz;

    impl TimeZone for MockSpringForwardTz {
        type Offset = FixedOffset;

        fn from_offset(_offset: &Self::Offset) -> Self {
            Self
        }

        fn offset_from_local_date(&self, _local: &NaiveDate) -> MappedLocalTime<Self::Offset> {
            MappedLocalTime::Single(FixedOffset::west_opt(5 * 3600).unwrap())
        }

        fn offset_from_local_datetime(
            &self,
            local: &NaiveDateTime,
        ) -> MappedLocalTime<Self::Offset> {
            // Simulate 2026-03-08 02:00..03:00 spring-forward gap (-05:00 -> -04:00).
            let gap_start = NaiveDate::from_ymd_opt(2026, 3, 8)
                .unwrap()
                .and_hms_opt(2, 0, 0)
                .unwrap();
            let gap_end = NaiveDate::from_ymd_opt(2026, 3, 8)
                .unwrap()
                .and_hms_opt(3, 0, 0)
                .unwrap();
            if *local >= gap_start && *local < gap_end {
                MappedLocalTime::None
            } else if *local < gap_start {
                MappedLocalTime::Single(FixedOffset::west_opt(5 * 3600).unwrap())
            } else {
                MappedLocalTime::Single(FixedOffset::west_opt(4 * 3600).unwrap())
            }
        }

        fn offset_from_utc_date(&self, _utc: &NaiveDate) -> Self::Offset {
            FixedOffset::west_opt(5 * 3600).unwrap()
        }

        fn offset_from_utc_datetime(&self, _utc: &NaiveDateTime) -> Self::Offset {
            FixedOffset::west_opt(5 * 3600).unwrap()
        }
    }

    #[test]
    fn resolve_datetime_advances_to_next_valid_minute_on_dst_spring_forward() {
        let spring_date = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
        let fallback = MockSpringForwardTz
            .from_local_datetime(
                &NaiveDate::from_ymd_opt(2026, 3, 7)
                    .unwrap()
                    .and_hms_opt(12, 0, 0)
                    .unwrap(),
            )
            .single()
            .unwrap();
        // 02:30 does not exist on 2026-03-08; must land on 03:00 on 2026-03-08, NOT fallback + 1h.
        let resolved = resolve_datetime_in_tz(&MockSpringForwardTz, spring_date, 2, 30, fallback);
        assert_eq!(resolved.date_naive(), spring_date);
        assert_eq!(resolved.hour(), 3);
        assert_eq!(resolved.minute(), 0);
    }

    #[test]
    fn startup_recovers_stuck_running_schedules_to_interrupted() {
        let dir = TempDir::new().unwrap();
        let db = Arc::new(Database::new_unchecked_for_test(dir.path()).unwrap());
        let mut stuck = ScanSchedule {
            path: dir.path().to_string_lossy().into_owned(),
            frequency: "daily".into(),
            hour: 3,
            minute: 0,
            enabled: true,
            last_status: "running".into(),
            ..Default::default()
        };
        let mut healthy = ScanSchedule {
            path: dir.path().to_string_lossy().into_owned(),
            frequency: "daily".into(),
            hour: 4,
            minute: 0,
            enabled: true,
            last_status: "ok".into(),
            ..Default::default()
        };
        db.save_schedule(&mut stuck).unwrap();
        db.save_schedule(&mut healthy).unwrap();

        let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
        let _sched = Scheduler::new(
            Arc::clone(&db),
            scanner,
            Arc::new(|_| Box::pin(async { Ok(ScheduledRunOutcome::default()) })),
        );

        assert_eq!(
            db.get_schedule(&stuck.id).unwrap().last_status,
            "interrupted"
        );
        assert_eq!(db.get_schedule(&healthy.id).unwrap().last_status, "ok");
    }

    #[tokio::test]
    async fn trigger_now_returns_already_running_when_busy() {
        let dir = TempDir::new().unwrap();
        let db = Arc::new(Database::new_unchecked_for_test(dir.path()).unwrap());
        let mut sched_row = ScanSchedule {
            path: dir.path().to_string_lossy().into_owned(),
            frequency: "daily".into(),
            enabled: true,
            ..Default::default()
        };
        db.save_schedule(&mut sched_row).unwrap();

        let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let rx_slot = Arc::new(std::sync::Mutex::new(Some(rx)));
        let scheduler = Scheduler::new(
            Arc::clone(&db),
            scanner,
            Arc::new(move |_| {
                let rx_opt = rx_slot.lock().unwrap().take();
                Box::pin(async move {
                    if let Some(rx) = rx_opt {
                        let _ = rx.await;
                    }
                    Ok(ScheduledRunOutcome::default())
                })
            }),
        );

        scheduler.trigger_now(&sched_row.id).await.unwrap();
        assert!(scheduler.is_running());
        assert_eq!(
            scheduler.trigger_now(&sched_row.id).await,
            Err(TriggerError::AlreadyRunning)
        );
        let _ = tx.send(());
    }

    #[test]
    fn compute_next_run_handles_hourly_daily_and_weekly() {
        let base_date = NaiveDate::from_ymd_opt(2026, 6, 10).unwrap(); // Wednesday (num_days_from_sunday = 3)
        let from = resolve_local_datetime(base_date, 10, 30, Local::now());

        let hourly_before = ScanSchedule {
            frequency: "hourly".into(),
            minute: 45,
            ..Default::default()
        };
        let next_h1 = compute_next_run(&hourly_before, from);
        assert_eq!(next_h1.hour(), 10);
        assert_eq!(next_h1.minute(), 45);

        let hourly_after = ScanSchedule {
            frequency: "hourly".into(),
            minute: 15,
            ..Default::default()
        };
        let next_h2 = compute_next_run(&hourly_after, from);
        assert_eq!(next_h2.hour(), 11);
        assert_eq!(next_h2.minute(), 15);

        let daily_past = ScanSchedule {
            frequency: "daily".into(),
            hour: 3,
            minute: 0,
            ..Default::default()
        };
        let next_d = compute_next_run(&daily_past, from);
        assert_eq!(
            next_d.date_naive(),
            NaiveDate::from_ymd_opt(2026, 6, 11).unwrap()
        );
        assert_eq!(next_d.hour(), 3);

        let weekly_same_day_past = ScanSchedule {
            frequency: "weekly".into(),
            weekday: 3, // Wednesday
            hour: 9,
            minute: 0,
            ..Default::default()
        };
        let next_w = compute_next_run(&weekly_same_day_past, from);
        assert_eq!(
            next_w.date_naive(),
            NaiveDate::from_ymd_opt(2026, 6, 17).unwrap()
        );
    }
}
