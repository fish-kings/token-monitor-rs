//! Ported from upstream `tests/shared/subscriptionDisplay.test.js`.

use super::*;

fn rates() -> BTreeMap<String, f64> {
    crate::currency::CURRENCIES.iter().map(|c| (c.code.to_string(), c.rate)).collect()
}

fn base(overrides: Value) -> Value {
    let mut v = json!({"id": "sub_test", "provider": "codex", "amountMinor": 7500, "currency": "HKD",
        "interval": "month", "intervalCount": 1, "startDate": "2026-02-01"});
    for (k, val) in overrides.as_object().unwrap() {
        v[k] = val.clone();
    }
    v
}

fn sub(overrides: Value) -> Subscription {
    let r = rates();
    parse_subscription(&base(overrides), Fx::Rates(&r)).unwrap()
}

fn top_up(overrides: Value) -> Subscription {
    let r = rates();
    let mut v = json!({"id": "top_test", "provider": "openrouter", "kind": "topup", "currency": "HKD",
        "topUps": [{"date": "2026-07-08", "amountMinor": 10000}]});
    for (k, val) in overrides.as_object().unwrap() {
        v[k] = val.clone();
    }
    parse_subscription(&v, Fx::Rates(&r)).unwrap()
}

#[test]
fn rejects_and_defaults() {
    assert!(parse_subscription(&json!(null), Fx::Bare).is_none());
    assert!(parse_subscription(&json!({"provider": "codex"}), Fx::Bare).is_none());
    assert!(parse_subscription(&json!({"startDate": "2026-02-01"}), Fx::Bare).is_none());
    assert!(parse_subscription(&json!({"provider": "codex", "startDate": "2026-02-30"}), Fx::Bare).is_none());
    let n = parse_subscription(
        &json!({"provider": "  Codex ", "startDate": "2026-02-01", "amountMinor": -50, "interval": "week",
            "intervalCount": 0, "nextRenewalOverride": "nope"}),
        Fx::Bare,
    )
    .unwrap();
    assert_eq!((n.provider.as_str(), n.amount_minor, n.interval, n.interval_count), ("codex", 0, "month", 1));
    assert!(n.next_renewal_override.is_none() && n.auto_renew);
    let list = parse_subscriptions(
        Some(&json!([{"id": "a", "provider": "codex", "startDate": "2026-02-01"},
            {"id": "a", "provider": "claude", "startDate": "2026-03-01"},
            {"id": "b", "provider": "claude", "startDate": "2026-03-01"}])),
        Fx::Bare,
    );
    assert_eq!(list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    // Bare keeps any three letters; the Hub/app API falls back to USD.
    assert_eq!(parse_subscription(&base(json!({"currency": "zar"})), Fx::Bare).unwrap().currency, "ZAR");
    assert_eq!(parse_subscription(&base(json!({"currency": "zar"})), Fx::Codes).unwrap().currency, "USD");
}

#[test]
fn renewal_anchoring() {
    let monthly = sub(json!({"startDate": "2026-01-31"}));
    for (today, renewal) in [
        ("2026-01-31", "2026-01-31"),
        ("2026-02-01", "2026-02-28"),
        ("2026-03-01", "2026-03-31"),
        ("2026-04-01", "2026-04-30"),
        ("2026-07-01", "2026-07-31"),
    ] {
        assert_eq!(next_renewal_date(&monthly, today), renewal, "{today}");
    }
    assert_eq!(next_renewal_date(&sub(json!({})), "2026-01-15"), "2026-02-01");
    let yearly = sub(json!({"startDate": "2024-02-29", "interval": "year"}));
    assert_eq!(next_renewal_date(&yearly, "2025-01-01"), "2025-02-28");
    assert_eq!(next_renewal_date(&yearly, "2028-01-01"), "2028-02-29");
    let quarterly = sub(json!({"startDate": "2026-01-15", "intervalCount": 3}));
    assert_eq!(next_renewal_date(&quarterly, "2026-04-16"), "2026-07-15");
    let shifted = sub(json!({"nextRenewalOverride": "2026-03-10"}));
    assert_eq!(next_renewal_date(&shifted, "2026-03-01"), "2026-03-10");
    assert_eq!(next_renewal_date(&shifted, "2026-03-11"), "2026-04-10");
    assert_eq!(days_until_renewal(&sub(json!({})), "2026-02-20"), Some(9));
    assert_eq!(
        coverage_end_date(&sub(json!({"autoRenew": false, "endDate": "2026-09-01"})), "2026-08-01"),
        "2026-09-01"
    );
}

#[test]
fn elapsed_and_non_renewing() {
    let monthly = sub(json!({}));
    assert_eq!(elapsed_periods(&monthly, "2026-01-31"), 0);
    assert_eq!(elapsed_periods(&monthly, "2026-03-01"), 2);
    assert_eq!(elapsed_periods(&monthly, "2026-08-01"), 7);
    assert_eq!(elapsed_periods(&sub(json!({"endDate": "2026-04-01"})), "2026-08-01"), 2);
    let once = sub(json!({"startDate": "2026-06-06", "autoRenew": false}));
    assert_eq!(next_renewal_date(&once, "2026-08-02"), "");
    assert_eq!(coverage_end_date(&once, "2026-08-02"), "2026-07-06");
    assert_eq!(paid_to_date_minor(&once, "2026-08-02"), 7500);
    assert_eq!(active_subscriptions(std::slice::from_ref(&once), "2026-08-02").len(), 0);
    assert_eq!(subscribed_months(&monthly, "2026-08-01"), 6);
    assert_eq!(subscribed_months(&monthly, "2026-07-31"), 5);
}

#[test]
fn monthly_amounts() {
    let r = rates();
    let fx = Fx::Rates(&r);
    assert_eq!(
        monthly_amount_usd(
            &sub(json!({"currency": "USD", "amountMinor": 24000, "interval": "year"})),
            fx,
            "2026-08-01"
        ),
        20.0
    );
    let list = vec![
        sub(json!({"id": "a", "currency": "USD", "amountMinor": 2000})),
        sub(json!({"id": "b", "currency": "HKD", "amountMinor": 7800})),
        sub(json!({"id": "c", "currency": "USD", "amountMinor": 5000, "endDate": "2026-05-01"})),
    ];
    assert_eq!((monthly_total_usd(&list, fx, "2026-08-01") * 100.0).round() / 100.0, 30.0);
}

#[test]
fn multi_period_history() {
    let r = rates();
    let fx = Fx::Rates(&r);
    let resumed = sub(json!({"id": "m", "provider": "claude", "periods": [
        {"planName": "Pro", "currency": "USD", "amountMinor": 2000, "startDate": "2026-01-01", "autoRenew": false, "endDate": "2026-03-01"},
        {"planName": "Max", "currency": "USD", "amountMinor": 10000, "startDate": "2026-04-01", "autoRenew": true}
    ]}));
    assert_eq!((resumed.plan_name.as_str(), resumed.amount_minor), ("Max", 10000));
    assert_eq!(subscription_status(&resumed, "2026-06-15"), Status::Active);
    assert_eq!(elapsed_periods(&resumed, "2026-06-15"), 5);
    assert_eq!(paid_to_date_usd(&resumed, fx, "2026-06-15"), 340.0);
    assert_eq!(subscribed_months(&resumed, "2026-06-15"), 4);
    let history = monthly_spend_history(std::slice::from_ref(&resumed), fx, 6, "2026-06-15");
    let totals: Vec<f64> = history.iter().map(|b| b.total_usd).collect();
    assert_eq!(totals, [20.0, 20.0, 0.0, 100.0, 100.0, 100.0]);
    let p = current_cycle_progress(&resumed, "2026-06-16").unwrap();
    assert_eq!(
        (p.cycle_start.as_str(), p.cycle_end.as_str(), p.elapsed_days, p.total_days, p.percent),
        ("2026-06-01", "2026-07-01", 15, 30, 50)
    );
}

#[test]
fn top_up_credit_projection() {
    let r = rates();
    let fx = Fx::Rates(&r);
    let relay = top_up(
        json!({"currency": "CNY", "topUps": [{"date": "2026-08-01", "amountMinor": 10000, "creditAmountMinor": 5000, "creditCurrency": "USD"}]}),
    );
    assert!(has_credit_conversion(&relay));
    assert_eq!(top_up_total_minor(&relay), 10000);
    let proj = top_up_projection(&relay, Some(30.0), "2026-08-11", "USD", fx).unwrap();
    assert_eq!((proj.daily_burn, proj.days_remaining, proj.exhaust_date.as_str()), (2.0, Some(15), "2026-08-26"));
}

#[test]
fn grouping_and_upcoming() {
    let r = rates();
    let fx = Fx::Rates(&r);
    let today = "2026-07-20";
    let list = vec![
        sub(json!({"id": "codex_plus", "amountMinor": 15600, "startDate": "2026-07-09"})),
        sub(json!({"id": "codex_pro", "amountMinor": 78800, "startDate": "2026-07-06"})),
        sub(json!({"id": "claude_pro", "provider": "claude", "amountMinor": 14500, "startDate": "2026-06-19"})),
        sub(
            json!({"id": "zed_old", "provider": "zed", "amountMinor": 4000, "startDate": "2026-01-01", "autoRenew": false, "endDate": "2026-03-01"}),
        ),
        top_up(json!({"id": "or_ledger"})),
        sub(json!({"id": "mj_a", "provider": "custom", "customName": "Midjourney", "amountMinor": 8000})),
        sub(json!({"id": "mj_b", "provider": "custom", "customName": "midjourney ", "amountMinor": 8000})),
    ];
    let groups = group_subscriptions_by_service(&list, fx, today);
    let keys: Vec<&str> = groups.iter().map(|g| g.key.as_str()).collect();
    assert_eq!(keys, ["codex", "custom:midjourney", "claude", "openrouter", "zed"]);
    assert_eq!(groups[0].records[0].subscription.id, "codex_pro");
    assert!(groups[4].ended);

    let list = vec![
        sub(json!({"id": "later", "provider": "claude", "amountMinor": 14500, "startDate": "2026-06-15"})),
        sub(json!({"id": "soon", "amountMinor": 15600, "startDate": "2026-06-22"})),
        sub(
            json!({"id": "ending", "provider": "grok", "amountMinor": 138900, "startDate": "2026-06-25", "autoRenew": false, "endDate": "2026-07-25"}),
        ),
        sub(
            json!({"id": "yearly", "provider": "zed", "amountMinor": 4000, "interval": "year", "startDate": "2026-01-01"}),
        ),
        top_up(json!({"id": "ledger"})),
    ];
    let items = upcoming_charges(&list, today, 30);
    let got: Vec<(&str, &str, i64)> =
        items.iter().map(|i| (i.subscription.id.as_str(), i.date.as_str(), i.days)).collect();
    assert_eq!(got, [("soon", "2026-07-22", 2), ("ending", "2026-07-25", 5), ("later", "2026-08-15", 26)]);
    assert!(items[1].ends && items[1].amount_minor == 0);
    let twice = sub(
        json!({"id": "twice", "provider": "claude", "currency": "USD", "amountMinor": 2000, "startDate": "2026-01-15"}),
    );
    assert_eq!(upcoming_charges_usd(std::slice::from_ref(&twice), fx, "2026-02-14", 30), 40.0);
}

#[test]
fn charges_between_events() {
    let today = "2026-07-20";
    let list = vec![
        sub(json!({"id": "monthly", "amountMinor": 15600, "startDate": "2026-06-09"})),
        sub(
            json!({"id": "stopping", "provider": "grok", "amountMinor": 1000, "startDate": "2026-06-25", "autoRenew": false}),
        ),
        sub(
            json!({"id": "moved", "provider": "claude", "amountMinor": 14500, "startDate": "2026-05-03", "nextRenewalOverride": "2026-07-28"}),
        ),
        top_up(json!({"id": "ledger"})),
    ];
    let events = charges_between(&list, "2026-07-01", "2026-08-31", today);
    let got: Vec<(&str, &str, ChargeKind, bool)> =
        events.iter().map(|e| (e.subscription.id.as_str(), e.date.as_str(), e.kind, e.projected)).collect();
    assert_eq!(
        got,
        [
            ("moved", "2026-07-03", ChargeKind::Charge, false),
            ("ledger", "2026-07-08", ChargeKind::TopUp, false),
            ("monthly", "2026-07-09", ChargeKind::Charge, false),
            ("stopping", "2026-07-25", ChargeKind::Ends, true),
            ("moved", "2026-07-28", ChargeKind::Charge, true),
            ("monthly", "2026-08-09", ChargeKind::Charge, true),
            ("moved", "2026-08-28", ChargeKind::Charge, true),
        ]
    );
}

#[test]
fn drafts_edit_plan_history() {
    let r = rates();
    let fx = Fx::Rates(&r);
    let record = parse_subscription(&json!({"provider": "codex", "periods": [
        {"id": "plus", "planName": "Plus", "amountMinor": 15600, "currency": "HKD", "startDate": "2026-03-06", "endDate": "2026-10-06", "autoRenew": false},
        {"id": "pro", "planName": "Pro", "amountMinor": 78800, "currency": "HKD", "startDate": "2026-10-06"}
    ]}), fx).unwrap();
    let drafts = period_drafts(&record);
    assert!(drafts.iter().all(|d| d.end_date.is_none()));
    assert!(period_draft_error(&drafts, "2026-12-07", fx).is_none());
    let mut moved = drafts.clone();
    moved[1].start_date = "2026-10-20".into();
    let settled = settle_period_drafts(&moved);
    assert_eq!(settled[0].end_date.as_deref(), Some("2026-10-20"));
    let earlier = new_period_draft(Some(&drafts[0]), true, "2026-12-07");
    assert_eq!(earlier.start_date, "2026-02-06");
    let mut with = vec![earlier.clone()];
    with.extend(drafts.clone());
    assert_eq!(period_draft_error(&with, "2026-12-07", fx).map(|e| e.1), Some("amount"));
    let fields: Vec<Option<i64>> =
        ["", "  ", "0", "0.00", "12.5", "-1", "abc"].iter().map(|f| amount_minor_from_field(f)).collect();
    assert_eq!(fields, [None, None, Some(0), Some(0), Some(1250), None, None]);
    let check = |a: Period, b: Period| period_draft_error(&[a, b], "2026-12-07", fx).map(|e| e.1);
    assert_eq!(
        check(Period { end_date: Some("2026-11-01".into()), ..drafts[0].clone() }, drafts[1].clone()),
        Some("overlap")
    );
    assert_eq!(
        check(drafts[0].clone(), Period { start_date: "2027-01-01".into(), ..drafts[1].clone() }),
        Some("futureDate")
    );
    assert_eq!(
        check(drafts[0].clone(), Period { currency: "JPY".into(), amount_minor: Some(150050), ..drafts[1].clone() }),
        Some("wholeAmount")
    );
}

#[test]
fn moved_renewals_and_paid_between() {
    let r = rates();
    let fx = Fx::Rates(&r);
    let early = sub(
        json!({"currency": "USD", "amountMinor": 2000, "startDate": "2026-06-20", "nextRenewalOverride": "2026-07-10"}),
    );
    let paid: Vec<i64> = ["2026-07-09", "2026-07-10", "2026-07-11", "2026-07-20", "2026-08-10"]
        .iter()
        .map(|d| paid_to_date_minor(&early, d))
        .collect();
    assert_eq!(paid, [2000, 4000, 4000, 4000, 6000]);
    assert_eq!(next_renewal_date(&early, "2026-07-11"), "2026-08-10");
    assert_eq!(next_charge_date(&early, "2026-07-11"), "2026-08-10");

    let list: Vec<Subscription> = [
        json!({"id": "codex", "provider": "codex", "currency": "USD", "periods": [
            {"id": "p1", "amountMinor": 2000, "currency": "USD", "startDate": "2026-03-06", "autoRenew": false, "endDate": "2026-10-06"},
            {"id": "p2", "amountMinor": 10000, "currency": "USD", "startDate": "2026-10-06"}]}),
        json!({"id": "zed", "provider": "zed", "amountMinor": 0, "currency": "USD", "interval": "year", "startDate": "2025-09-01"}),
        json!({"id": "ds", "provider": "deepseek", "kind": "topup", "currency": "USD", "topUps": [{"date": "2026-05-09", "amountMinor": 500}, {"date": "2025-12-20", "amountMinor": 300}]}),
    ]
    .iter()
    .filter_map(|v| parse_subscription(v, fx))
    .collect();
    let refs: Vec<&Subscription> = list.iter().collect();
    assert_eq!(first_paid_date(&refs, ""), "2025-12-20");
    let all = paid_between(&list, fx, "2025-12-20", "2026-12-07", "2026-12-07");
    assert_eq!(all.by_group.get("codex").copied(), Some(440.0));
    assert_eq!(all.by_group.get("deepseek").copied(), Some(8.0));
    assert_eq!((all.total_usd, all.count), (448.0, 12));
}

#[test]
fn documents_and_currency_checks() {
    let first = subscription_document(&[], "", Fx::Codes);
    let second = subscription_document(&[], first["updatedAt"].as_str().unwrap(), Fx::Codes);
    assert!(second["updatedAt"].as_str().unwrap() > first["updatedAt"].as_str().unwrap());
    assert!(!is_stale_subscription_write(&empty_subscription_document(), Some(&json!(""))));
    assert!(is_stale_subscription_write(&first, Some(&json!(""))));
    assert_eq!(
        find_unsupported_currency(&[json!({"currency": "USD", "periods": [{"currency": "ZAR"}]})]),
        Some("ZAR".into())
    );
    assert_eq!(
        find_unsupported_currency(&[json!({"currency": "USD", "topUps": [{"creditCurrency": "BTC"}]})]),
        Some("BTC".into())
    );
    assert_eq!(find_unsupported_currency(&[json!({"currency": "twd"})]), None);
    // Round trip is stable (ids and updatedAt kept).
    let s = sub(json!({}));
    assert_eq!(parse_subscription(&s.to_value(), Fx::Codes).unwrap(), s);
}

#[test]
fn binding_ladder() {
    let s = sub(json!({"binding": {"profileName": "work", "accountKey": "old"}}));
    let providers = vec![
        json!({"provider": "codex", "accountName": "home", "accountKey": "a"}),
        json!({"provider": "codex", "accountName": "work", "accountKey": "b"}),
    ];
    assert_eq!(match_provider_account(&s, &providers).unwrap()["accountKey"], "b");
    let lost = sub(json!({"binding": {"profileName": "gone"}}));
    assert!(needs_rebinding(&lost, &providers));
    let unbound = sub(json!({"bindingMode": "none"}));
    assert!(match_provider_account(&unbound, &providers[..1]).is_none());
    assert!(is_balance_only_account(&json!({"windows": [{"metric": "credits"}, {"metric": "spend"}]})));
    assert!(!is_balance_only_account(&json!({"windows": [{"metric": "credits"}, {}]})));
}
