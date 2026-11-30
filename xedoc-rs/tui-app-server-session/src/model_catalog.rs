use super::AppServerSession;
use super::bootstrap_request_error;
use super::model_preset_from_api_model;
use color_eyre::eyre::Result;
use uuid::Uuid;
use xedoc_app_server_client::AppServerRequestHandle;
use xedoc_app_server_protocol::ClientRequest;
use xedoc_app_server_protocol::ModelListParams;
use xedoc_app_server_protocol::ModelListResponse;
use xedoc_app_server_protocol::RequestId;
use xedoc_protocol::openai_models::ModelPreset;
use xedoc_tui_settings::model_catalog::ModelCatalogSource;

pub async fn list_models_with_request_handle(
    request_handle: AppServerRequestHandle,
) -> Result<Vec<ModelPreset>> {
    let response = request_handle
        .request_typed::<ModelListResponse>(ClientRequest::ModelList {
            request_id: RequestId::String(format!("model-list-{}", Uuid::new_v4())),
            params: ModelListParams {
                cursor: None,
                limit: None,
                include_hidden: Some(true),
                cached_only: false,
            },
        })
        .await
        .map_err(|err| bootstrap_request_error("model/list failed while refreshing models", err))?;
    Ok(response
        .data
        .into_iter()
        .map(model_preset_from_api_model)
        .collect())
}

impl AppServerSession {
    pub async fn refresh_models(&mut self) -> Result<Vec<ModelPreset>> {
        let models = list_models_with_request_handle(self.request_handle()).await?;
        self.apply_refreshed_models(&models);
        Ok(models)
    }

    pub fn apply_refreshed_models(&mut self, models: &[ModelPreset]) {
        self.available_models = models.to_vec();
        self.model_catalog_source = ModelCatalogSource::Refreshed;
        if let Some(default_model) = models
            .iter()
            .find(|model| model.is_default)
            .map(|model| model.model.clone())
            .or_else(|| models.first().map(|model| model.model.clone()))
        {
            self.default_model = Some(default_model);
        }
    }
}
