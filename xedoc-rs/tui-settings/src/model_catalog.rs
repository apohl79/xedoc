use std::convert::Infallible;
use xedoc_protocol::openai_models::ModelPreset;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelCatalogSource {
    CachedSnapshot,
    Refreshed,
}

#[derive(Debug, Clone)]
pub struct ModelCatalog {
    models: Vec<ModelPreset>,
    source: ModelCatalogSource,
}

impl ModelCatalog {
    pub fn new(models: Vec<ModelPreset>) -> Self {
        Self::with_source(models, ModelCatalogSource::Refreshed)
    }

    pub fn with_source(models: Vec<ModelPreset>, source: ModelCatalogSource) -> Self {
        Self { models, source }
    }

    pub fn source(&self) -> ModelCatalogSource {
        self.source
    }

    pub fn authoritative_models(&self) -> &[ModelPreset] {
        match self.source() {
            ModelCatalogSource::CachedSnapshot => &[],
            ModelCatalogSource::Refreshed => &self.models,
        }
    }

    pub fn try_list_models(&self) -> Result<Vec<ModelPreset>, Infallible> {
        Ok(self.models.clone())
    }
}
