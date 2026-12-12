//! Extract requested or allocated GPU counts from Slurm resource fields.

/// Prefer the aggregate GPU count. Adding typed counts to it would count
/// the same GPUs twice. Missing counts stay unknown, distinct from zero.
pub fn gpus(tres: &str) -> Option<u64> {
    let mut typed = None;
    for (key, value) in tres.split(',').filter_map(|item| item.split_once('=')) {
        if key == "gres/gpu" {
            return value.parse().ok();
        }
        if key.starts_with("gres/gpu:") {
            typed = Some(typed.unwrap_or(0u64).checked_add(value.parse().ok()?)?);
        }
    }
    typed
}
