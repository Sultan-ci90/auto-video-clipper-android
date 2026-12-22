pub mod ass;
pub mod feedback;
pub mod runtime;
pub mod scoring;
pub mod signals;
pub mod types;

pub(crate) fn sanitize_finite_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        fallback
    }
}

pub(crate) fn sanitize_unit(value: f64) -> f64 {
    sanitize_finite_or(value, 0.0).clamp(0.0, 1.0)
}

pub(crate) fn sanitize_nonneg(value: f64) -> f64 {
    sanitize_finite_or(value, 0.0).max(0.0)
}
