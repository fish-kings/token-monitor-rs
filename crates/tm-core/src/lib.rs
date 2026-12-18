//! Token Monitor core: the data model and presentation rules shared by the
//! desktop app, the collector and (later) the CLI and Hub.

pub mod catalog;
pub mod client_prefs;
pub mod compact;
pub mod currency;
pub mod demo;
pub mod device;
pub mod format;
pub mod history;
pub mod l10n;
pub mod model_vendor;
pub mod projects;
pub mod sessions;
pub mod usage;

use usage::Period;

/// Which accounting period the main window shows (the DAY/MONTH/TOTAL tabs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PeriodKind {
    #[default]
    Today,
    Month,
    AllTime,
}

impl PeriodKind {
    pub const ALL: [PeriodKind; 3] = [PeriodKind::Today, PeriodKind::Month, PeriodKind::AllTime];

    /// Tab label (`index.html` period tabs).
    pub fn tab_label(self) -> &'static str {
        match self {
            PeriodKind::Today => "DAY",
            PeriodKind::Month => "MONTH",
            PeriodKind::AllTime => "TOTAL",
        }
    }
}

/// One collection result: the three accounting periods.
#[derive(Debug, Clone, Default)]
pub struct UsageSummary {
    pub today: Period,
    pub month: Period,
    pub all_time: Period,
}

impl UsageSummary {
    pub fn period(&self, kind: PeriodKind) -> &Period {
        match kind {
            PeriodKind::Today => &self.today,
            PeriodKind::Month => &self.month,
            PeriodKind::AllTime => &self.all_time,
        }
    }
}
pub mod archive;
pub mod theme_presets;
