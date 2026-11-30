use super::App;
use crate::app_event::AppEvent;
use chrono::Datelike;
use chrono::TimeZone;
use chrono::Utc;
use std::time::Instant;
use xedoc_config::types::ProviderBudgetKind;
use xedoc_tui_events::ProviderBudgetUsage;

impl App {
    pub(super) fn refresh_provider_budget_usage(&mut self) {
        self.provider_budget_refresh_generation =
            self.provider_budget_refresh_generation.wrapping_add(1);
        if self.provider_budget_refresh_in_flight {
            return;
        }
        self.provider_budget_refresh_in_flight = true;
        let generation = self.provider_budget_refresh_generation;
        let budgets = self.config.provider_budgets.clone();
        let state_db = self.state_db.clone();
        let app_event_tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let started_at = Instant::now();
            let now = Utc::now();
            let mut usage = Vec::new();
            if let Some(state_db) = state_db {
                for (provider_id, budget) in &budgets {
                    let Some(limit) = budget.usd.filter(|limit| *limit > 0.0) else {
                        continue;
                    };
                    let budget_started_at = match budget.kind {
                        ProviderBudgetKind::None => continue,
                        ProviderBudgetKind::Prepaid => {
                            budget.started_at.unwrap_or_else(|| now.timestamp())
                        }
                        ProviderBudgetKind::Monthly => {
                            provider_budget_month_start(now, budget.reset_day.unwrap_or(1))
                        }
                    };
                    match state_db
                        .provider_cost_since(provider_id, budget_started_at)
                        .await
                    {
                        Ok(cost) => usage.push(ProviderBudgetUsage {
                            provider_id: provider_id.clone(),
                            budget_usd: limit,
                            used_usd: cost,
                            percentage: ((cost / limit) * 100.0).round() as i64,
                        }),
                        Err(error) => tracing::warn!(
                            error = %error,
                            provider_id,
                            "failed to read provider budget usage"
                        ),
                    }
                }
            }
            tracing::info!(
                duration_ms = %started_at.elapsed().as_millis(),
                provider_count = usage.len(),
                "provider budget usage refreshed"
            );
            app_event_tx.send(AppEvent::ProviderBudgetUsageLoaded {
                generation,
                budgets,
                usage,
            });
        });
    }
}

fn provider_budget_month_start(now: chrono::DateTime<Utc>, reset_day: u8) -> i64 {
    let current = provider_budget_reset_at(now.year(), now.month(), reset_day).unwrap_or(now);
    if current <= now {
        return current.timestamp();
    }
    let (year, month) = match now.month() {
        1 => (now.year() - 1, 12),
        month => (now.year(), month - 1),
    };
    provider_budget_reset_at(year, month, reset_day)
        .unwrap_or(now)
        .timestamp()
}

fn provider_budget_reset_at(year: i32, month: u32, reset_day: u8) -> Option<chrono::DateTime<Utc>> {
    let (next_year, next_month) = match month {
        12 => (year + 1, 1),
        month => (year, month + 1),
    };
    let last_day = Utc
        .with_ymd_and_hms(next_year, next_month, 1, 0, 0, 0)
        .single()?
        .checked_sub_days(chrono::Days::new(1))?
        .day();
    Utc.with_ymd_and_hms(
        year,
        month,
        u32::from(reset_day).clamp(1, last_day),
        0,
        0,
        0,
    )
    .single()
}
