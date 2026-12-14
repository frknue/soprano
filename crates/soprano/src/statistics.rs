//! The app side of the statistics board: usage history across Claude Code, Codex, Antigravity,
//! omp (`omp stats` through the login shell, then its `stats.db`), OpenCode, and Hermes, plus the
//! folders the workspace works in, as the board's [`StatisticsHost`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::Entity;
use soprano_agents::usage::{
    AgyUsageStatistics, ClaudeCodeUsageStatistics, CodexUsageStatistics, CombinedUsageStatistics,
    HermesUsageStatistics, OmpUsageStatistics, OpenCodeUsageStatistics, UsageStatisticsService,
};
use soprano_launch::{CommandRunner, RunOptions};
use soprano_model::Workspace;
use soprano_statistics::StatisticsHost;

use crate::views::sidebar::watched_cwds;

/// How long `omp stats` may take to ingest the session files written since its last run.
const SYNC_TIMEOUT: Duration = Duration::from_secs(120);

/// The board's host: Claude Code, Codex, Antigravity, omp, OpenCode, and Hermes records on this
/// computer, with the usage of every folder a tab works in listed under the folder's name (as the
/// sidebar shows it).
pub fn host(workspace: Entity<Workspace>) -> StatisticsHost {
    let home = soprano_platform::paths::home_dir();
    let temp = std::env::temp_dir();
    let config_directory = std::env::var("PI_CONFIG_DIR").ok();
    let database = OmpUsageStatistics::default_database_path(config_directory.as_deref(), &home);
    let omp_home = home.clone();
    let omp: Arc<dyn UsageStatisticsService> =
        Arc::new(OmpUsageStatistics::new(database, move || sync(&omp_home)));
    let claude: Arc<dyn UsageStatisticsService> =
        Arc::new(ClaudeCodeUsageStatistics::new(home.clone(), temp.clone()));
    let codex: Arc<dyn UsageStatisticsService> =
        Arc::new(CodexUsageStatistics::new(home.clone(), temp.clone()));
    let agy: Arc<dyn UsageStatisticsService> = Arc::new(AgyUsageStatistics::new(home.clone(), temp.clone()));
    let opencode: Arc<dyn UsageStatisticsService> =
        Arc::new(OpenCodeUsageStatistics::new(home.clone(), temp.clone()));
    let hermes: Arc<dyn UsageStatisticsService> = Arc::new(HermesUsageStatistics::new(home, temp));
    let usage = CombinedUsageStatistics::new(vec![omp, claude, codex, agy, opencode, hermes]);
    StatisticsHost::service(Arc::new(usage)).folders(move |cx| {
        watched_cwds(workspace.read(cx))
            .into_iter()
            .map(|cwd| {
                let title = soprano_model::terminal_title::folder_name(&cwd);
                (PathBuf::from(cwd), title)
            })
            .collect()
    })
}

/// `omp stats --summary`: omp ingests what it wrote since the last run, then prints a summary
/// nobody reads. Run like an agent pane's command, so omp is found on the login shell's PATH.
fn sync(home: &std::path::Path) -> Result<(), String> {
    let arguments = ["omp", "stats", "--summary"].map(String::from);
    let mut options = RunOptions::with_timeout(SYNC_TIMEOUT);
    options.working_directory = Some(home.to_path_buf());
    let result = CommandRunner::default()
        .run_cli(&arguments, &BTreeMap::new(), options)
        .map_err(|error| error.to_string())?;
    if result.succeeded() { Ok(()) } else { Err(result.failure_message_running("omp")) }
}
