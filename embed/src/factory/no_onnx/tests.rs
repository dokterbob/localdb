use super::*;

const REBUILD: &str = "--features local-onnx";

#[test]
fn intel_mac_messages_never_suggest_rebuilding_with_onnx() {
    let errors = [
        onnx_unavailable(true),
        model_needs_onnx("bge-small-en-v1.5", true),
        no_local_backend(true),
        coreml_failed(EmbedError::Internal("load failed".to_string()), true),
    ];
    for error in errors {
        let message = error.to_string();
        assert!(!message.contains(REBUILD), "{message}");
        assert!(message.contains("Intel Mac"), "{message}");
        assert!(message.contains("hosted provider"), "{message}");
    }
}

#[test]
fn other_targets_are_told_to_rebuild_with_onnx() {
    let errors = [
        onnx_unavailable(false),
        model_needs_onnx("bge-small-en-v1.5", false),
        no_local_backend(false),
        coreml_failed(EmbedError::Internal("load failed".to_string()), false),
    ];
    for error in errors {
        let message = error.to_string();
        assert!(message.contains(REBUILD), "{message}");
        assert!(!message.contains("Intel Mac"), "{message}");
    }
}

#[test]
fn model_needs_onnx_names_the_rejected_and_the_coreml_model() {
    for intel_mac in [true, false] {
        let message = model_needs_onnx("bge-small-en-v1.5", intel_mac).to_string();
        assert!(message.contains("'bge-small-en-v1.5'"), "{message}");
        assert!(
            message.contains("'pplx-embed-context-v1-0.6b'"),
            "{message}"
        );
    }
}

/// The variant selects the process exit code, so the added advice must not
/// change it, and the original cause must stay readable.
#[test]
fn coreml_failure_keeps_its_variant_and_cause() {
    let missing = coreml_failed(EmbedError::ModelMissing("no bundle".to_string()), true);
    assert!(
        matches!(&missing, EmbedError::ModelMissing(m)
            if m.contains("no bundle") && m.contains("no ONNX backend")),
        "{missing:?}"
    );

    let internal = coreml_failed(EmbedError::Internal("load failed".to_string()), true);
    assert!(
        matches!(&internal, EmbedError::Internal(m)
            if m.contains("load failed") && m.contains("no ONNX backend")),
        "{internal:?}"
    );

    let io = coreml_failed(EmbedError::Io(std::io::Error::other("disk full")), true);
    assert!(matches!(io, EmbedError::Io(_)), "{io:?}");
}
