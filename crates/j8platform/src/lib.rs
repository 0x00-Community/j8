use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use functable::{ExecBatch, Executor, MultiThreadExecutor};
use j8framework::{Error, ModuleLoad, Platform, Scope, Task, TypedModuleLookup};
use j8lockfree::OnceBox;

const LOCALE_VARS: [&str; 3] = ["LC_ALL", "LC_MESSAGES", "LANG"];

const ZONEINFO: &str = "zoneinfo/";

const LOCALTIME: &str = "/etc/localtime";

pub struct DefaultPlatform {
    threads: NonZeroUsize,
    /// Started by the first work that is shared: most scripts have none, and a thread per processor takes longer to start than they run.
    pool: OnceBox<MultiThreadExecutor>,
    start: Instant,
    host: Host,
}

struct Host {
    locale: Option<String>,
    time_zone: Option<String>,
}

impl Host {
    fn detect() -> Self {
        Self { locale: Self::locale(), time_zone: Self::time_zone() }
    }

    fn locale() -> Option<String> {
        let posix = LOCALE_VARS.iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))?;
        let tag = posix.split(['.', '@']).next().unwrap_or_default().replace('_', "-");
        (!tag.is_empty() && tag != "C" && tag != "POSIX").then_some(tag)
    }

    fn time_zone() -> Option<String> {
        let named = |path: &str| path.rsplit_once(ZONEINFO).map_or_else(|| path.to_owned(), |(_, name)| name.to_owned());
        match std::env::var("TZ") {
            Ok(tz) if !tz.is_empty() => Some(named(tz.trim_start_matches(':'))),
            _ => std::fs::read_link(LOCALTIME).ok().and_then(|p| p.to_str().and_then(|p| p.rsplit_once(ZONEINFO)).map(|(_, name)| name.to_owned())),
        }
    }
}

impl Default for DefaultPlatform {
    fn default() -> Self {
        Self::from(std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN))
    }
}

impl From<NonZeroUsize> for DefaultPlatform {
    fn from(n: NonZeroUsize) -> Self {
        Self { threads: n, pool: OnceBox::new(), start: Instant::now(), host: Host::detect() }
    }
}

impl j8framework::Pool for DefaultPlatform {
    fn threads(&self) -> usize {
        self.pool.get().map_or(self.threads.get(), Executor::threads)
    }

    fn run(&self, tasks: Vec<Task<'_>>) {
        let mut batch = ExecBatch::new();
        for task in tasks {
            batch.add(task, None);
        }
        self.pool.get_or_init(|| MultiThreadExecutor::from(self.threads)).execute(batch);
    }
}

impl Platform for DefaultPlatform {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn wall_clock(&self) -> Duration {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
    }

    fn load_module(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), Error> {
        let base = std::path::Path::new(referrer).parent().unwrap_or_else(|| std::path::Path::new("."));
        let read = dunce::canonicalize(base.join(specifier)).and_then(|path| Ok((path.display().to_string(), std::fs::read_to_string(&path)?)));
        read.map_err(|_| scope.module_not_found(referrer, specifier))
    }

    fn load_typed_module(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str, module_type: &str, _: &TypedModuleLookup<'_>) -> Result<ModuleLoad, Error> {
        if !matches!(module_type, "json" | "text") {
            return Err(scope.module_type_unknown(specifier, module_type));
        }
        let (path, text) = self.load_module(scope, referrer, specifier)?;
        Ok(if module_type == "json" { ModuleLoad::Json { path, text } } else { ModuleLoad::Text { path, text } })
    }

    fn locale(&self) -> Option<String> {
        self.host.locale.clone()
    }

    fn time_zone(&self) -> Option<String> {
        self.host.time_zone.clone()
    }

    fn print(&self, line: &str) {
        println!("{line}");
    }
}
