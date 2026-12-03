//! FrameFix çekirdeği: AI videolarında çift kare ve kare atlama tespiti ve düzeltmesi.

pub mod analyze;
pub mod auth;
pub mod update;
pub mod audio;
pub mod flow;
pub mod interp;
pub mod lossless;
pub mod plan;
pub mod render;
pub mod report;
pub mod rife;
pub mod video;

pub use analyze::{analyze, Analysis, AnalysisConfig, Event, EventKind, FixAction, Progress, Sensitivity};
pub use plan::{build_plan, build_plan_opts, OutFrame, Plan, PlanOptions};

/// Yumuşatma penceresinin her iki yandaki kare sayısı
pub const SMOOTH_HALF: usize = 4;

/// Analizin olaylarından planı üretir (süre serbest)
pub fn plan_for(a: &Analysis) -> Plan {
    build_plan(a.frame_count, &a.events, &a.cut_pairs(), SMOOTH_HALF)
}

/// Olaylardan planı üretir; `keep_duration`: çıktı kaynakla aynı sayıda kare olur
pub fn plan_with(a: &Analysis, events: &[Event], keep_duration: bool) -> Plan {
    build_plan_opts(a.frame_count, events, &a.cut_pairs(), PlanOptions { smooth_half: SMOOTH_HALF, keep_duration })
}
