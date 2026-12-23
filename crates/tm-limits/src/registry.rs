//! The provider registry (`limits/registry.js`): binds each provider's
//! account declaration to its limits module, in catalog order. Everything
//! that used to be hand-wired per provider (the fetcher table, the slot
//! fetcher, the physical bound) is derived from these entries.

use std::sync::Arc;

use serde_json::Value;
use tm_core::limits::catalog::{catalog_index, is_provider_id, parse_limit_providers};

use crate::error::ProbeError;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};
use crate::slot_fetcher::fetch_account_slots;

/// A closed set of providers, in catalog order.
#[derive(Clone, Default)]
pub struct Registry {
    providers: Vec<Arc<dyn LimitsProvider>>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.providers.iter().map(|p| p.id())).finish()
    }
}

impl Registry {
    /// Validate and order `providers` (unique catalog ids, valid
    /// declarations).
    pub fn new(providers: Vec<Arc<dyn LimitsProvider>>) -> Result<Self, String> {
        let mut seen = std::collections::HashSet::new();
        for p in &providers {
            let id = p.id();
            if !is_provider_id(id) {
                return Err(format!("limits registry: {id} is not a catalog provider"));
            }
            if !seen.insert(id) {
                return Err(format!("limits registry: {id} registered twice"));
            }
            p.declaration().validate()?;
        }
        let mut providers = providers;
        providers.sort_by_key(|p| catalog_index(p.id()));
        Ok(Registry { providers })
    }

    /// The built-in providers (`providers/mod.rs`).
    pub fn builtin() -> Self {
        Self::new(crate::providers::builtin()).expect("built-in limits providers are valid")
    }

    pub fn get(&self, id: &str) -> Option<&Arc<dyn LimitsProvider>> {
        self.providers.iter().find(|p| p.id() == id)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    pub fn ids(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.providers.iter().map(|p| p.id())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn LimitsProvider>> {
        self.providers.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// `parseLimitProviders`, restricted to registered providers: `None`
    /// (omitted) means every registered provider; an explicit list keeps
    /// known ids in order, once.
    pub fn parse_providers(&self, value: Option<&[String]>) -> Vec<String> {
        parse_limit_providers(value).into_iter().filter(|id| self.contains(id)).map(str::to_string).collect()
    }

    /// `LIMIT_PROVIDER_FETCHERS[id]`: the slot fetcher for account-slot
    /// providers, else the provider's own fetch.
    pub fn fetch(
        &self,
        id: &str,
        options: &ProbeOptions,
        ctx: &ProbeContext,
    ) -> Option<Result<Vec<Value>, ProbeError>> {
        let provider = self.get(id)?;
        let decl = provider.declaration();
        Some(if decl.account_slots && !decl.account_slot_owner {
            let collect = |o: &ProbeOptions, c: &ProbeContext| fetch_account_slots(provider.as_ref(), o, c);
            provider.fetch_account_slot_snapshot(options, ctx, &collect).unwrap_or_else(|| collect(options, ctx))
        } else {
            provider.fetch(options, ctx)
        })
    }
}
