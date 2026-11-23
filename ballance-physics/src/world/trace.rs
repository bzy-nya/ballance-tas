//! Process settings for the optional physics diagnostics.
use std::{str::FromStr, sync::OnceLock};

pub(super) struct Settings {
    pub ccd_samples: Option<u32>,
    pub collision: Option<f64>,
    pub easing: Option<f64>,
    pub impact: Option<f64>,
    pub normal: Option<f64>,
    pub query: Option<f64>,
    pub query_feature: Option<u32>,
    pub query_features: Option<Vec<u32>>,
    pub query_history: Option<u32>,
    pub query_walk: bool,
    pub sleep: bool,
}

impl Settings {
    #[cold]
    fn read() -> Self {
        fn read<T: FromStr>(key: &str) -> Option<T> {
            std::env::var(key).ok()?.parse().ok()
        }
        Self {
            ccd_samples: read("BALLANCE_CCD_SAMPLES"),
            collision: read("BALLANCE_COLLISION_TRACE"),
            easing: read("BALLANCE_EASING_TRACE"),
            impact: read("BALLANCE_IMPACT_TRACE"),
            normal: read("BALLANCE_NORMAL_TRACE"),
            query: read("BALLANCE_QUERY_TRACE"),
            query_feature: read("BALLANCE_QUERY_FEATURE"),
            query_features: std::env::var("BALLANCE_QUERY_FEATURES")
                .ok()
                .map(|value| value.split(',').filter_map(|v| v.parse().ok()).collect()),
            query_history: read("BALLANCE_QUERY_HISTORY"),
            query_walk: std::env::var_os("BALLANCE_QUERY_WALK").is_some(),
            sleep: std::env::var_os("BALLANCE_SLEEP_TRACE").is_some(),
        }
    }
}

#[inline]
pub(super) fn settings() -> &'static Settings {
    // Retail uses IVP_IF for development logging and compiles those tests
    // out of the collision and pressure loops. Keep Rust's process-level
    // filters available without looking up the environment in those loops.
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(Settings::read)
}
