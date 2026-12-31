//! Token Monitor core: the data model and presentation rules shared by the
//! desktop app, the collector and (later) the CLI and Hub.

pub mod archive;
pub mod catalog;
pub mod client_prefs;
pub mod compact;
pub mod currency;
pub mod demo;
pub mod device;
pub mod format;
pub mod history;
pub mod l10n;
pub mod model_alias;
pub mod model_vendor;
pub mod projects;
pub mod ranges;
pub mod session_live;
pub mod session_resume;
pub mod sessions;
pub mod subscription;
pub mod theme_presets;
pub mod usage;

use std::collections::BTreeMap;

use usage::Period;

/// Which usage range the main window shows: the three accounting periods
/// (the DAY/MONTH/TOTAL tabs) plus the native ranges the MONTH tab's menu
/// selects (upstream `fixedPeriodRanges.MONTH_MODES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum PeriodKind {
    #[default]
    Today,
    Month,
    AllTime,
    Yesterday,
    Week,
    Last7,
    Last30,
}

impl PeriodKind {
    /// The accounting periods every scan reports (the three tab slots).
    pub const ALL: [PeriodKind; 3] = [PeriodKind::Today, PeriodKind::Month, PeriodKind::AllTime];
    /// `NATIVE_RANGE_NAMES` (`usage/scanWindows.js`).
    pub const RANGES: [PeriodKind; 4] =
        [PeriodKind::Yesterday, PeriodKind::Week, PeriodKind::Last7, PeriodKind::Last30];
    /// `MONTH_MODES`: the MONTH tab's menu, in menu order.
    pub const MONTH_MODES: [PeriodKind; 5] =
        [PeriodKind::Month, PeriodKind::Yesterday, PeriodKind::Week, PeriodKind::Last7, PeriodKind::Last30];

    /// Upstream id (`today`, `month`, `allTime`, `yesterday`, `week`,
    /// `last7`, `last30`).
    pub fn id(self) -> &'static str {
        match self {
            PeriodKind::Today => "today",
            PeriodKind::Month => "month",
            PeriodKind::AllTime => "allTime",
            PeriodKind::Yesterday => "yesterday",
            PeriodKind::Week => "week",
            PeriodKind::Last7 => "last7",
            PeriodKind::Last30 => "last30",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [Self::ALL.as_slice(), Self::RANGES.as_slice()].concat().into_iter().find(|k| k.id() == id)
    }

    /// `normalizeMonthMode`: a MONTH menu value, else This month.
    pub fn month_mode(id: &str) -> Self {
        Self::from_id(id).filter(|k| Self::MONTH_MODES.contains(k)).unwrap_or(PeriodKind::Month)
    }

    /// `isDerived`: a range composed from days rather than an accounting period.
    pub fn is_range(self) -> bool {
        Self::RANGES.contains(&self)
    }

    /// `slotForSelection`: the tab a selection lights up.
    pub fn slot(self) -> Self {
        if self.is_range() { PeriodKind::Month } else { self }
    }

    /// Tab label (`index.html` period tabs, `fixedPeriodRanges.LABELS`).
    pub fn tab_label(self) -> &'static str {
        match self {
            PeriodKind::Today => "DAY",
            PeriodKind::Month => "MONTH",
            PeriodKind::AllTime => "TOTAL",
            PeriodKind::Yesterday => "YDAY",
            PeriodKind::Week => "WEEK",
            PeriodKind::Last7 => "7D",
            PeriodKind::Last30 => "30D",
        }
    }
}

/// One collection result: the three accounting periods plus the native
/// ranges (`nativeRanges` / `nativeRangeWindows`) when the scanner could
/// compose them for this calendar.
#[derive(Debug, Clone, Default)]
pub struct UsageSummary {
    pub today: Period,
    pub month: Period,
    pub all_time: Period,
    pub ranges: BTreeMap<PeriodKind, Period>,
    /// Inclusive local `(start, end)` day keys of each range in `ranges`.
    pub range_windows: BTreeMap<PeriodKind, (String, String)>,
}

static EMPTY_PERIOD: std::sync::LazyLock<Period> = std::sync::LazyLock::new(Period::default);

impl UsageSummary {
    /// The period for `kind`; a range the collector did not compose is empty
    /// (see [`UsageSummary::range`]).
    pub fn period(&self, kind: PeriodKind) -> &Period {
        match kind {
            PeriodKind::Today => &self.today,
            PeriodKind::Month => &self.month,
            PeriodKind::AllTime => &self.all_time,
            range => self.ranges.get(&range).unwrap_or(&EMPTY_PERIOD),
        }
    }

    /// A composed native range, if any.
    pub fn range(&self, kind: PeriodKind) -> Option<&Period> {
        self.ranges.get(&kind)
    }

    pub fn period_mut(&mut self, kind: PeriodKind) -> Option<&mut Period> {
        match kind {
            PeriodKind::Today => Some(&mut self.today),
            PeriodKind::Month => Some(&mut self.month),
            PeriodKind::AllTime => Some(&mut self.all_time),
            range => self.ranges.get_mut(&range),
        }
    }
}
pub mod limits;
