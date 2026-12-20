//! Adapter contract for itemized checkout. Only a trusted merchant connector may
//! supply a bound final quote. Never accept a model or DOM assertion as a quote.
use crate::{ui_approvals::owned, ui_schedules::timestamp};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub sku: String,
    pub quantity: u32,
    pub destination_id: String,
}

impl Item {
    pub(crate) fn terms(&self) -> io::Result<String> {
        if self.quantity == 0
            || [&self.sku, &self.destination_id].iter().any(|s| {
                s.trim().is_empty() || s.len() > 256 || s.trim() != s.as_str() || s.as_str() == "*"
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Provide an exact SKU, quantity and destination",
            ));
        }
        Ok(kageha_core::policy::input_digest(&json!(self)))
    }
}

pub struct Quote<'a> {
    pub account: &'a str,
    pub merchant: &'a str,
    pub item: &'a Item,
    pub currency: &'a str,
    /// Final amount including taxes and shipping.
    pub total_cents: i64,
    pub valid_until_epoch_seconds: i64,
    /// Stable across restarts and shared by every worker handling this order.
    pub intent: &'a str,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Confirm,
    Inspect,
    Dispatch {
        reservation_id: String,
        grant_id: String,
    },
}

/// The caller holds the app connection during admission, never during network I/O.
pub fn reserve(db: &Connection, q: &Quote<'_>) -> io::Result<Decision> {
    let now = timestamp();
    let journal = owned(db)?;
    if crate::ui_pause::paused(db)
        || q.valid_until_epoch_seconds <= now
        || q.total_cents <= 0
        || [q.intent, q.account, q.merchant]
            .iter()
            .any(|s| s.is_empty() || s.trim() != *s || *s == "*" || s.len() > 256)
        || ["payment", "checkout", "itemized_checkout"]
            .iter()
            .any(|a| journal.requires_manual(a))
    {
        return Ok(Decision::Confirm);
    }
    let terms = q.item.terms()?;
    let key = kageha_core::policy::input_digest(&json!([q.account, q.merchant, q.intent]));
    let matched = journal
        .match_and_reserve_standing_grant(
            "owner",
            "itemized_checkout",
            q.account,
            q.merchant,
            Some(q.total_cents),
            Some(q.currency),
            Some(&terms),
            &key,
            now,
        )
        .map_err(|e| io::Error::other(e.message))?;
    match matched {
        Some(m) if m.replayed => Ok(Decision::Inspect),
        Some(m) => Ok(Decision::Dispatch {
            reservation_id: m
                .reservation_id
                .ok_or_else(|| io::Error::other("Missing reservation"))?,
            grant_id: m.grant_id,
        }),
        None => Ok(Decision::Confirm),
    }
}

/// Missing receipts hold the allowance until the merchant confirms the order.
pub fn record(db: &Connection, reservation: &str, receipt: Option<&str>) -> io::Result<bool> {
    let receipt = receipt.filter(|s| !s.trim().is_empty());
    owned(db)?
        .settle_spending_reservation(
            reservation,
            if receipt.is_some() {
                "settled"
            } else {
                "uncertain"
            },
            receipt,
            timestamp(),
        )
        .map_err(|e| io::Error::other(e.message))
}

pub(crate) fn validate_rule(body: &Value, now: i64) -> io::Result<String> {
    let item: Item = serde_json::from_value(body["item"].clone())?;
    let currency = body["currency"].as_str().unwrap_or_default();
    let one = body["max_per_action_cents"].as_i64().unwrap_or(0);
    let total = body["max_cumulative_cents"].as_i64().unwrap_or(0);
    if one <= 0
        || total < one
        || body["expires_at"].as_i64().unwrap_or(0) <= now
        || currency.len() != 3
        || !currency.bytes().all(|b| b.is_ascii_uppercase())
        || ["account", "recipient"].iter().any(|k| {
            body[k]
                .as_str()
                .is_none_or(|s| s.trim().is_empty() || s.trim() == "*")
        })
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"Itemized checkout requires an account, merchant, currency, both spending limits and an expiry"));
    }
    item.terms()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn simulated_orders_share_one_limit_and_hold_on_lost_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sqlite");
        let db = Connection::open(&path).unwrap();
        crate::ui_approvals::initialize(&db).unwrap();
        let item = Item {
            sku: "ink".into(),
            quantity: 1,
            destination_id: "home".into(),
        };
        let now = timestamp();
        let rule = json!({"account":"user","recipient":"test.invalid","currency":"CAD","item":item,"max_per_action_cents":4000,"max_cumulative_cents":5000,"expires_at":now+3600});
        let terms = validate_rule(&rule, now).unwrap();
        let j = owned(&db).unwrap();
        let grant = j
            .create_standing_grant(
                "owner",
                "user",
                "itemized_checkout",
                "test.invalid",
                &[],
                Some("CAD"),
                Some(4000),
                Some(5000),
                Some(&terms),
                Some(now + 3600),
                now,
            )
            .unwrap();
        let quote = |id| Quote {
            item: &item,
            account: "user",
            merchant: "test.invalid",
            currency: "CAD",
            total_cents: 3000,
            valid_until_epoch_seconds: now + 3600,
            intent: id,
        };
        crate::ui_pause::set(&db, true).unwrap();
        assert_eq!(reserve(&db, &quote("a")).unwrap(), Decision::Confirm);
        crate::ui_pause::set(&db, false).unwrap();
        assert_eq!(
            reserve(
                &db,
                &Quote {
                    total_cents: 4500,
                    ..quote("x")
                }
            )
            .unwrap(),
            Decision::Confirm
        );
        assert_eq!(
            reserve(
                &db,
                &Quote {
                    item: &Item {
                        quantity: 2,
                        ..serde_json::from_value(rule["item"].clone()).unwrap()
                    },
                    ..quote("x")
                }
            )
            .unwrap(),
            Decision::Confirm
        );
        let run = |id| reserve(&Connection::open(&path).unwrap(), &quote(id)).unwrap();
        let results = std::thread::scope(|s| {
            let a = s.spawn(|| run("a"));
            let b = s.spawn(|| run("b"));
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(
            results
                .iter()
                .filter(|d| matches!(d, Decision::Dispatch { .. }))
                .count(),
            1
        );
        let i = usize::from(matches!(results[1], Decision::Dispatch { .. }));
        let Decision::Dispatch { reservation_id, .. } = &results[i] else {
            unreachable!()
        };
        record(&db, reservation_id, None).unwrap();
        let id = ["a", "b"][i];
        assert_eq!(run(id), Decision::Inspect);
        assert_eq!(run("c"), Decision::Confirm);
        assert!(record(&db, reservation_id, Some("receipt")).unwrap());
        assert_eq!(run(id), Decision::Inspect);
        j.revoke_standing_grant(grant["id"].as_str().unwrap(), now)
            .unwrap();
        assert_eq!(
            reserve(
                &db,
                &Quote {
                    total_cents: 500,
                    ..quote("d")
                }
            )
            .unwrap(),
            Decision::Confirm
        );
    }
}
