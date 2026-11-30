use std::sync::Arc;

use xedoc_app_server_protocol::Model;
use xedoc_app_server_protocol::ModelServiceTier;
use xedoc_app_server_protocol::ModelUpgradeInfo;
use xedoc_app_server_protocol::ReasoningEffortOption;
use xedoc_core::ThreadManager;
use xedoc_http_client::HttpClientFactory;
use xedoc_models_manager::manager::RefreshStrategy;
use xedoc_protocol::openai_models::ModelPreset;
use xedoc_protocol::openai_models::ReasoningEffortPreset;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelCatalogRead {
    InMemory,
    LoadIfNeeded,
}

pub(crate) async fn supported_models(
    thread_manager: Arc<ThreadManager>,
    include_hidden: bool,
    catalog_read: ModelCatalogRead,
    http_client_factory: HttpClientFactory,
) -> Vec<Model> {
    let models_manager = thread_manager.get_models_manager();
    let presets = match models_manager.try_list_models() {
        Ok(presets) if !presets.is_empty() => presets,
        _ if catalog_read == ModelCatalogRead::InMemory => Vec::new(),
        _ => {
            thread_manager
                .list_models(RefreshStrategy::Offline, http_client_factory)
                .await
        }
    };

    presets
        .into_iter()
        .filter(|preset| include_hidden || preset.show_in_picker)
        .map(model_from_preset)
        .collect()
}

pub(crate) fn model_from_preset(preset: ModelPreset) -> Model {
    Model {
        id: preset.id.to_string(),
        model: preset.model.to_string(),
        provider_id: preset.provider_id,
        upgrade: preset.upgrade.as_ref().map(|upgrade| upgrade.id.clone()),
        upgrade_info: preset.upgrade.as_ref().map(|upgrade| ModelUpgradeInfo {
            model: upgrade.id.clone(),
            upgrade_copy: upgrade.upgrade_copy.clone(),
            model_link: upgrade.model_link.clone(),
            migration_markdown: upgrade.migration_markdown.clone(),
        }),
        availability_nux: preset.availability_nux.map(Into::into),
        display_name: preset.display_name.to_string(),
        description: preset.description.to_string(),
        availability: preset.availability.into(),
        hidden: !preset.show_in_picker,
        supported_reasoning_efforts: reasoning_efforts_from_preset(
            preset.supported_reasoning_efforts,
        ),
        default_reasoning_effort: preset.default_reasoning_effort,
        input_modalities: preset.input_modalities,
        supports_personality: preset.supports_personality,
        additional_speed_tiers: preset.additional_speed_tiers,
        service_tiers: preset
            .service_tiers
            .into_iter()
            .map(|service_tier| ModelServiceTier {
                id: service_tier.id,
                name: service_tier.name,
                description: service_tier.description,
            })
            .collect(),
        default_service_tier: preset.default_service_tier,
        is_default: preset.is_default,
    }
}

fn reasoning_efforts_from_preset(
    efforts: Vec<ReasoningEffortPreset>,
) -> Vec<ReasoningEffortOption> {
    efforts
        .into_iter()
        .map(|preset| ReasoningEffortOption {
            reasoning_effort: preset.effort,
            description: preset.description,
        })
        .collect()
}
