//! Wire types for the Anthropic OAuth usage endpoint.
//!
//! Every field is `Option<T>` or has `#[serde(default)]` — the endpoint is
//! undocumented and the shape varies across plan tiers and over time. The
//! lossy `serde(default)` approach matches claudebar's jq pattern of
//! `.field // empty`.

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::usage::{AnthropicSnapshot, Cents, ExtraUsage, ModelQuota, UsageShare, UsageWindow};

/// Top-level response from `GET /api/oauth/usage`.
#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub struct UsageResponse {
    #[serde(default)]
    pub five_hour: Option<Window>,
    #[serde(default)]
    pub seven_day: Option<Window>,
    #[serde(default)]
    pub seven_day_sonnet: Option<Window>,
    #[serde(default)]
    pub limits: Vec<Limit>,
    #[serde(default)]
    pub extra_usage: Option<ExtraUsageBlock>,
    /// Per-product split of the weekly window (Claude Code, Chats, Cowork,
    /// Claude Duet, …). Not a quota of its own: every row counts against
    /// `seven_day`.
    #[serde(default)]
    pub seven_day_breakdown: Option<Breakdown>,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub struct Breakdown {
    #[serde(default)]
    pub rows: Vec<BreakdownRow>,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub struct BreakdownRow {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// Share of the week's usage that went to this product (rows sum to ~100).
    #[serde(default, deserialize_with = "de_f64_or_null")]
    pub percent: f64,
    /// How much of the weekly limit this product used.
    #[serde(default, deserialize_with = "de_f64_or_null")]
    pub percent_of_limit: f64,
}

/// Newer Anthropic responses expose model-specific weekly quotas in `limits`.
#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub struct Limit {
    #[serde(default)]
    pub kind: String,
    #[serde(default, deserialize_with = "de_f64_or_null")]
    pub percent: f64,
    #[serde(default)]
    pub resets_at: Option<String>,
    #[serde(default)]
    pub scope: Option<LimitScope>,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub struct LimitScope {
    #[serde(default)]
    pub model: Option<LimitModel>,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub struct LimitModel {
    #[serde(default)]
    pub display_name: Option<String>,
}

/// A single usage window — `utilization` is `0..=100` (integer percent).
#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub struct Window {
    #[serde(default)]
    pub utilization: f64,
    #[serde(default)]
    pub resets_at: Option<String>,
}

/// Pay-as-you-go extra usage. Both money values are integer cents, but the
/// API sometimes returns them as floats (e.g. `0.0`) so we accept either.
#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub struct ExtraUsageBlock {
    #[serde(default)]
    pub is_enabled: bool,
    #[serde(default, deserialize_with = "de_int_or_float")]
    pub monthly_limit: i64,
    #[serde(default, deserialize_with = "de_int_or_float")]
    pub used_credits: i64,
}

/// Accept JSON int or float, truncating floats. Mirrors claudebar's
/// `(.field // 0) | floor` jq pattern.
fn de_int_or_float<'de, D>(d: D) -> std::result::Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::Null => Ok(0),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(f) = n.as_f64() {
                Ok(f as i64)
            } else {
                Err(serde::de::Error::custom("number out of i64 range"))
            }
        }
        other => Err(serde::de::Error::custom(format!(
            "expected number or null, got {other:?}"
        ))),
    }
}

fn de_f64_or_null<'de, D>(d: D) -> std::result::Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::Null => Ok(0.0),
        serde_json::Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| serde::de::Error::custom("number out of f64 range")),
        other => Err(serde::de::Error::custom(format!(
            "expected number or null, got {other:?}"
        ))),
    }
}

impl UsageResponse {
    /// Lift the wire response into our canonical [`AnthropicSnapshot`].
    ///
    /// `plan_label` is the rendered plan name ("Max 5x" etc.), derived from
    /// the credentials file (since the usage endpoint doesn't include it).
    pub fn into_snapshot(self, plan_label: String) -> AnthropicSnapshot {
        // Window durations are constants per claudebar:172-173.
        const SESSION: SignedDuration = SignedDuration::from_hours(5);
        const WEEKLY: SignedDuration = SignedDuration::from_hours(7 * 24);

        fn to_window(w: Option<Window>, dur: SignedDuration) -> UsageWindow {
            let Some(w) = w else {
                return UsageWindow {
                    utilization_pct: 0,
                    resets_at: None,
                    window_duration: dur,
                };
            };
            UsageWindow {
                // Round to nearest, matching claudebar's `| round` jq filter.
                utilization_pct: w.utilization.round() as i32,
                resets_at: w
                    .resets_at
                    .as_deref()
                    .and_then(|s| s.parse::<Timestamp>().ok()),
                window_duration: dur,
            }
        }

        let model_quotas = self.model_quotas(WEEKLY);
        let fable = model_quotas
            .iter()
            .find(|quota| quota.name.eq_ignore_ascii_case("fable"))
            .map(|quota| quota.window.clone());
        let weekly_breakdown = self.weekly_breakdown();
        let session = to_window(self.five_hour, SESSION);
        let weekly = to_window(self.seven_day, WEEKLY);
        let sonnet = self.seven_day_sonnet.map(|w| to_window(Some(w), WEEKLY));
        let extra = self
            .extra_usage
            .filter(|e| e.is_enabled)
            .map(|e| ExtraUsage {
                limit: Cents(e.monthly_limit),
                spent: Cents(e.used_credits),
            });

        AnthropicSnapshot {
            plan: plan_label,
            session,
            weekly,
            sonnet,
            fable,
            model_quotas,
            weekly_breakdown,
            extra,
        }
    }

    fn weekly_breakdown(&self) -> Vec<UsageShare> {
        let Some(b) = self.seven_day_breakdown.as_ref() else {
            return Vec::new();
        };
        b.rows
            .iter()
            .filter_map(|row| {
                let key = row.key.trim();
                let name = row
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or(key);
                if name.is_empty() {
                    return None;
                }
                Some(UsageShare {
                    key: key.to_string(),
                    name: name.to_string(),
                    share_pct: row.percent.round() as i32,
                    limit_pct: row.percent_of_limit.round() as i32,
                })
            })
            .collect()
    }

    fn model_quotas(&self, dur: SignedDuration) -> Vec<ModelQuota> {
        self.limits
            .iter()
            .filter_map(|limit| {
                if limit.kind != "weekly_scoped" {
                    return None;
                }
                let name = limit
                    .scope
                    .as_ref()
                    .and_then(|scope| scope.model.as_ref())
                    .and_then(|model| model.display_name.as_deref())?
                    .trim();
                if name.is_empty() {
                    return None;
                }
                Some(ModelQuota {
                    name: name.to_string(),
                    window: UsageWindow {
                        utilization_pct: limit.percent.round() as i32,
                        resets_at: limit
                            .resets_at
                            .as_deref()
                            .and_then(|s| s.parse::<Timestamp>().ok()),
                        window_duration: dur,
                    },
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_response() {
        let raw = r#"{
            "five_hour":         {"utilization": 42.7, "resets_at": "2026-05-23T17:30:00Z"},
            "seven_day":         {"utilization": 27.0, "resets_at": "2026-05-30T12:00:00Z"},
            "seven_day_sonnet":  {"utilization":  4.2, "resets_at": "2026-05-30T12:00:00Z"},
            "extra_usage":       {"is_enabled": true, "monthly_limit": 5000, "used_credits": 250}
        }"#;
        let resp: UsageResponse = serde_json::from_str(raw).unwrap();
        let snap = resp.into_snapshot("Max 5x".into());
        assert_eq!(snap.session.utilization_pct, 43); // rounded
        assert_eq!(snap.weekly.utilization_pct, 27);
        assert_eq!(snap.sonnet.as_ref().unwrap().utilization_pct, 4);
        assert!(snap.fable.is_none());
        assert_eq!(snap.extra.unwrap().limit.0, 5000);
        assert_eq!(snap.extra.unwrap().spent.0, 250);
        assert!(snap.session.resets_at.is_some());
    }

    #[test]
    fn missing_sonnet_and_extra_are_none() {
        let raw = r#"{
            "five_hour": {"utilization": 0, "resets_at": "2026-05-23T17:30:00Z"},
            "seven_day": {"utilization": 0, "resets_at": "2026-05-30T12:00:00Z"}
        }"#;
        let resp: UsageResponse = serde_json::from_str(raw).unwrap();
        let snap = resp.into_snapshot("Pro".into());
        assert!(snap.sonnet.is_none());
        assert!(snap.fable.is_none());
        assert!(snap.extra.is_none());
    }

    #[test]
    fn parses_fable_weekly_quota_from_limits() {
        let raw = r#"{
            "five_hour": {"utilization": 10},
            "seven_day": {"utilization": 20},
            "limits": [
                {
                    "kind": "weekly_scoped",
                    "percent": 52,
                    "resets_at": "2026-07-07T12:00:00.009272-03:00",
                    "scope": {
                        "model": {
                            "id": null,
                            "display_name": "Fable"
                        },
                        "surface": null
                    }
                }
            ]
        }"#;
        let resp: UsageResponse = serde_json::from_str(raw).unwrap();
        let snap = resp.into_snapshot("Max 5x".into());
        let fable = snap.fable.as_ref().unwrap();
        assert_eq!(fable.utilization_pct, 52);
        assert_eq!(
            crate::format::rfc3339(fable.resets_at.unwrap()),
            "2026-07-07T15:00:00.009272+00:00"
        );
        assert_eq!(fable.window_duration, SignedDuration::from_hours(7 * 24));
        assert_eq!(snap.model_quotas.len(), 1);
        assert_eq!(snap.model_quotas[0].name, "Fable");
    }

    #[test]
    fn parses_weekly_breakdown_rows() {
        let raw = r#"{
            "five_hour": null,
            "seven_day": {"utilization": 58.0},
            "seven_day_breakdown": {
                "as_of": "2026-12-11T09:53:31.017484+00:00",
                "rows": [
                    {"key": "claude_code", "display_name": "Claude Code", "percent": 70, "percent_of_limit": 40.6},
                    {"key": "claude_duet", "display_name": "Claude Duet", "percent": 30, "percent_of_limit": 17.4},
                    {"key": "other", "display_name": null, "percent": null, "percent_of_limit": 0},
                    {"key": "", "display_name": "  "}
                ]
            }
        }"#;
        let resp: UsageResponse = serde_json::from_str(raw).unwrap();
        let snap = resp.into_snapshot("Max 5x".into());
        let rows = &snap.weekly_breakdown;
        assert_eq!(rows.len(), 3, "a row with neither key nor name is dropped");
        assert_eq!(rows[0].name, "Claude Code");
        assert_eq!(rows[0].share_pct, 70);
        assert_eq!(rows[0].limit_pct, 41);
        assert_eq!(rows[1].key, "claude_duet");
        assert_eq!(rows[1].name, "Claude Duet");
        assert_eq!(rows[1].limit_pct, 17);
        assert_eq!(rows[2].name, "other", "falls back to the key");
        assert_eq!(rows[2].share_pct, 0);
    }

    #[test]
    fn missing_breakdown_is_empty() {
        let resp: UsageResponse =
            serde_json::from_str(r#"{"seven_day": {"utilization": 1}}"#).unwrap();
        assert!(resp.into_snapshot("Pro".into()).weekly_breakdown.is_empty());
    }

    #[test]
    fn disabled_extra_usage_becomes_none() {
        let raw = r#"{
            "five_hour": {"utilization": 0},
            "seven_day": {"utilization": 0},
            "extra_usage": {"is_enabled": false, "monthly_limit": 5000, "used_credits": 0}
        }"#;
        let resp: UsageResponse = serde_json::from_str(raw).unwrap();
        let snap = resp.into_snapshot("Pro".into());
        assert!(snap.extra.is_none());
    }

    #[test]
    fn empty_object_yields_neutral_snapshot() {
        let resp: UsageResponse = serde_json::from_str("{}").unwrap();
        let snap = resp.into_snapshot("Unknown".into());
        assert_eq!(snap.session.utilization_pct, 0);
        assert_eq!(snap.weekly.utilization_pct, 0);
        assert!(snap.session.resets_at.is_none());
    }

    #[test]
    fn unparseable_reset_becomes_none() {
        let raw = r#"{
            "five_hour": {"utilization": 50, "resets_at": "not a date"},
            "seven_day": {"utilization": 0}
        }"#;
        let resp: UsageResponse = serde_json::from_str(raw).unwrap();
        let snap = resp.into_snapshot("Pro".into());
        assert!(snap.session.resets_at.is_none());
        assert_eq!(snap.session.utilization_pct, 50);
    }
}
