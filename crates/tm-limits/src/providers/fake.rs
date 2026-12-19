//! A scriptable provider for tests. It answers from a queue (the last
//! answer repeats) or a handler closure and records every call. Never
//! registered in the built-in list; tests build a `Registry` with it under
//! any catalog id.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tm_core::limits::RefreshScope;

use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions, SlotDispatch};

type Handler = dyn Fn(&ProbeOptions, &ProbeContext) -> Result<Vec<Value>, ProbeError> + Send + Sync;

/// One recorded call.
#[derive(Debug, Clone)]
pub struct FakeCall {
    pub scope: RefreshScope,
    pub reason: String,
    pub refresh_scope: Option<RefreshScope>,
    pub slot: Option<SlotDispatch>,
    /// The `<id>ApiKey` setting the call saw (slot isolation checks).
    pub api_key: String,
}

pub struct FakeProvider {
    decl: AccountDeclaration,
    answers: Mutex<VecDeque<Result<Vec<Value>, ProbeError>>>,
    handler: Option<Box<Handler>>,
    pub calls: Mutex<Vec<FakeCall>>,
}

impl FakeProvider {
    /// A single-source provider under catalog id `id`.
    pub fn new(id: &'static str) -> Self {
        FakeProvider {
            decl: AccountDeclaration::new(
                id,
                vec![AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Single,
                    products: &["fake"],
                }],
            ),
            answers: Mutex::new(VecDeque::new()),
            handler: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// An account-slot provider: credential `<id>ApiKey` (env `FAKE_API_KEY`).
    pub fn with_slots(id: &'static str, key: &'static str) -> Self {
        let mut p = Self::new(id);
        p.decl.fields = vec![AccountField::credential(key).env_fallback(&["FAKE_API_KEY"])];
        p.decl.form_fields = vec![FormField { key, required: true, secret: true }];
        p.decl.status_credential = Some(key);
        p.decl.account_slots = true;
        p
    }

    pub fn declaration_mut(&mut self) -> &mut AccountDeclaration {
        &mut self.decl
    }

    /// Answer with `f` instead of the queue.
    pub fn handler(
        mut self,
        f: impl Fn(&ProbeOptions, &ProbeContext) -> Result<Vec<Value>, ProbeError> + Send + Sync + 'static,
    ) -> Self {
        self.handler = Some(Box::new(f));
        self
    }

    pub fn push(&self, answer: Result<Vec<Value>, ProbeError>) {
        self.answers.lock().unwrap_or_else(|e| e.into_inner()).push_back(answer);
    }

    pub fn into_arc(self) -> Arc<Self> {
        Arc::new(self)
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().map(|c| c.len()).unwrap_or(0)
    }

    /// A healthy row with one session window at `used` percent.
    pub fn ok_row(id: &str, account_key: &str, used: f64) -> Value {
        json!({
            "provider": id,
            "status": "ok",
            "accountKey": account_key,
            "updatedAt": tm_core::limits::util::iso_from_ms(tm_core::limits::util::now_ms()),
            "windows": [{ "kind": "session", "usedPercent": used }]
        })
    }
}

impl LimitsProvider for FakeProvider {
    fn declaration(&self) -> &AccountDeclaration {
        &self.decl
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        // Settings first, then the field's env fallback (as real providers
        // resolve the default account).
        let key = self
            .decl
            .fields
            .iter()
            .find(|f| Some(f.key) == self.decl.status_credential)
            .map(|f| {
                let v = options.text(f.key);
                if v.is_empty() {
                    f.env_fallback.iter().find_map(|k| ctx.env.get(*k).cloned()).unwrap_or_default()
                } else {
                    v
                }
            })
            .unwrap_or_default();
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(FakeCall {
                scope: ctx.scope.clone(),
                reason: ctx.reason.clone(),
                refresh_scope: options.refresh_scope.clone(),
                slot: ctx.slot.clone(),
                api_key: key,
            });
        }
        if let Some(handler) = &self.handler {
            return handler(options, ctx);
        }
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        match answers.len() {
            0 => Ok(vec![json!({ "provider": self.decl.id, "status": "notConfigured" })]),
            1 => answers.front().cloned().unwrap_or_else(|| Ok(Vec::new())),
            _ => answers.pop_front().unwrap_or_else(|| Ok(Vec::new())),
        }
    }
}
