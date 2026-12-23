//! Error wording for builds without the `local-onnx` feature.
//!
//! The target is a parameter rather than a `cfg` inside each message, so every
//! wording is testable from any host.

use crate::error::EmbedError;

/// Whether this build targets an Intel Mac, where `local-onnx` cannot be
/// enabled: the pinned ONNX Runtime package has no library for that target.
pub(super) const INTEL_MAC: bool = cfg!(all(target_os = "macos", target_arch = "x86_64"));

/// Provider `local-onnx` was requested explicitly.
pub(super) fn onnx_unavailable(intel_mac: bool) -> EmbedError {
    EmbedError::Internal(if intel_mac {
        "provider 'local-onnx' is not available on Intel Macs. \
         Choose a hosted provider, or try provider 'local-coreml' \
         (untested on Intel Macs)."
            .to_string()
    } else {
        "provider 'local-onnx' requires the 'local-onnx' feature flag. \
         Rebuild with `--features local-onnx` or choose a hosted provider."
            .to_string()
    })
}

/// Provider `local` was asked for a model that only the ONNX backend runs.
pub(super) fn model_needs_onnx(model: &str, intel_mac: bool) -> EmbedError {
    EmbedError::Internal(if intel_mac {
        format!(
            "provider 'local' with model '{model}' needs the ONNX backend, which is \
             not available on Intel Macs. Choose a hosted provider, or try model \
             'pplx-embed-context-v1-0.6b' via CoreML (untested on Intel Macs)."
        )
    } else {
        format!(
            "provider 'local' with model '{model}' needs the 'local-onnx' feature \
             (only 'pplx-embed-context-v1-0.6b' is available via CoreML). \
             Rebuild with `--features local-onnx`."
        )
    })
}

/// Provider `local` in a build with neither local backend.
pub(super) fn no_local_backend(intel_mac: bool) -> EmbedError {
    EmbedError::Internal(if intel_mac {
        "provider 'local' requires a local backend, and this build has none. \
         Choose a hosted provider, or rebuild with `--features local-coreml` \
         (untested on Intel Macs); the ONNX backend is not available there."
            .to_string()
    } else {
        "provider 'local' requires a local backend: rebuild with \
         `--features local-onnx` (all platforms) or `--features local-coreml` \
         (macOS), or choose a hosted provider."
            .to_string()
    })
}

/// Provider `local` tried CoreML, which failed with `error`.
///
/// The variant is preserved because it decides the exit code. Variants that
/// carry no free-form message pass through unchanged.
pub(super) fn coreml_failed(error: EmbedError, intel_mac: bool) -> EmbedError {
    let advice = if intel_mac {
        "ONNX is not available on Intel Macs. Choose a hosted provider."
    } else {
        "Rebuild with `--features local-onnx` or choose a hosted provider."
    };
    let explain = |cause: String| {
        format!(
            "CoreML embedder unavailable: {cause} \
             (this build has no ONNX backend to fall back to). {advice}"
        )
    };
    match error {
        EmbedError::ModelMissing(cause) => EmbedError::ModelMissing(explain(cause)),
        EmbedError::Internal(cause) => EmbedError::Internal(explain(cause)),
        other => other,
    }
}

#[cfg(test)]
mod tests;
