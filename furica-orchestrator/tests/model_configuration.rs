mod support;
use furica_orchestrator::configuration::application::{
    ModelProtocol, ModelReference, OrchestratorConfig,
};
use furica_orchestrator::infrastructure::components;
use serde_json::{Value, json};

#[test]
fn catalog_rejects_ambiguous_or_dangling_selections_and_invalid_base_urls() {
    let directory = tempfile::tempdir().unwrap();
    let original = support::config(directory.path());
    let mut c = original.clone();
    c.models.providers.push(c.models.providers[0].clone());
    assert!(c.validate().is_err());
    let mut c = original.clone();
    let duplicate = c.models.providers[0].models[0].clone();
    c.models.providers[0].models.push(duplicate);
    assert!(c.validate().is_err());
    let mut c = original.clone();
    c.models.default.as_mut().unwrap().model = "missing".into();
    assert!(c.validate().is_err());
    let mut c = original.clone();
    c.models
        .overrides
        .insert("unknown".into(), c.models.default.clone().unwrap());
    assert!(c.validate().is_err());
    let mut c = original.clone();
    c.models.overrides.insert(
        "route".into(),
        ModelReference {
            provider: "missing".into(),
            model: "test".into(),
        },
    );
    assert!(c.validate().is_err());
    for base_url in [
        "https://key@example.com/v1",
        "https://example.com/v1?key=secret",
        "https://example.com/v1#fragment",
        "http://example.com/v1",
    ] {
        let mut c = original.clone();
        c.models.providers[0].base_url = base_url.into();
        assert!(c.validate().is_err());
    }
    for (protocol, suffix) in [
        (ModelProtocol::OpenaiCompatible, "chat/completions"),
        (ModelProtocol::OpenaiResponses, "responses"),
        (ModelProtocol::Anthropic, "messages"),
    ] {
        let mut p = original.models.providers[0].clone();
        p.protocol = protocol;
        p.base_url = "https://example.com/custom/v1/".into();
        assert_eq!(
            p.endpoint(),
            format!("https://example.com/custom/v1/{suffix}")
        );
    }
    let mut obsolete = serde_json::to_value(&original).unwrap();
    obsolete["models"]["providers"][0]["isolation_scope"] = json!("removed");
    assert!(serde_json::from_value::<OrchestratorConfig>(obsolete).is_err());
}

#[tokio::test]
async fn purpose_overrides_resolve_and_credentials_are_direct_values() {
    let directory = tempfile::tempdir().unwrap();
    let mut c = support::config(directory.path());
    c.acp = None;
    let mut p = c.models.providers[0].clone();
    p.id = "inactive".into();
    p.api_key = "direct-second-provider-key".into();
    c.models.providers.push(p);
    let mut fast = c.models.providers[0].models[0].clone();
    fast.id = "fast".into();
    c.models.providers[0].models.push(fast);
    c.models.overrides.insert(
        "route".into(),
        ModelReference {
            provider: "test".into(),
            model: "fast".into(),
        },
    );
    let instance = components::assemble(&c, "test".into()).await.unwrap();
    let source = |purpose| {
        serde_json::from_str::<Value>(instance.model_for(purpose).unwrap().continuation_source())
            .unwrap()[2]
            .clone()
    };
    assert_eq!(source("route"), "fast");
    assert_eq!(source("reply"), "test");
    assert_eq!(source("summary"), "test");
    c.models.default.as_mut().unwrap().provider = "inactive".into();
    assert!(components::assemble(&c, "test".into()).await.is_ok());
}
