use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use vantry_pos::escpos::{ESC_BOLD_ON, ESC_INIT, GS_PARTIAL_CUT, encode_receipt};
use vantry_pos::journal::{Journal, JournalRecord, next_tx_id};
use vantry_pos::pos::{Basket, Catalog, Challenge25Outcome, Product, Tender};
use vantry_pos::vat::{VatRate, format_gbp};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn sample_catalog() -> Catalog {
    let mut catalog = Catalog::new();
    catalog.insert(Product {
        barcode: "50001001".to_string(),
        name: "Sourdough Loaf".to_string(),
        unit_net_pence: 250,
        vat_rate: VatRate::Zero,
        min_age: None,
    });
    catalog.insert(Product {
        barcode: "50002002".to_string(),
        name: "Child Car Seat".to_string(),
        unit_net_pence: 1_999,
        vat_rate: VatRate::Reduced,
        min_age: None,
    });
    catalog.insert(Product {
        barcode: "50003003".to_string(),
        name: "USB-C Cable".to_string(),
        unit_net_pence: 499,
        vat_rate: VatRate::Standard,
        min_age: None,
    });
    catalog.insert(Product {
        barcode: "50004004".to_string(),
        name: "Somerset Cider 500ml".to_string(),
        unit_net_pence: 333,
        vat_rate: VatRate::Standard,
        min_age: Some(18),
    });
    catalog
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let custom_path = std::env::args_os().nth(1).map(PathBuf::from);
    let journal_path = match &custom_path {
        Some(p) => p.clone(),
        None => std::env::temp_dir().join(format!("vantry-pos-demo-{}.jsonl", std::process::id())),
    };

    let ts = now_secs();
    let existing = Journal::load_all(&journal_path)?;
    let mut tx_id = next_tx_id(&existing);
    let mut journal = Journal::open(&journal_path)?;
    let catalog = sample_catalog();

    // 1. Challenge-25 refusal path (logged durably, sale blocked).
    let mut refused_basket = Basket::new(tx_id, "cashier-01");
    refused_basket.scan(&catalog, "50004004", 1)?;
    let blocked = refused_basket.checkout(&[Tender::Cash { tendered_pence: 500 }], ts);
    println!("Pre-check gate: {}", blocked.unwrap_err());
    let refusal = refused_basket.record_age_check("50004004", Challenge25Outcome::Refused, ts)?;
    journal.append(&JournalRecord::Compliance(refusal))?;
    let refused = refused_basket.checkout(&[Tender::Cash { tendered_pence: 500 }], ts);
    println!("Refused gate:   {}", refused.unwrap_err());
    tx_id += 1;

    // 2. Full checkout with zero/reduced/standard VAT, discount, refund, Challenge-25 pass, split tender.
    let mut basket = Basket::new(tx_id, "cashier-01");
    basket.scan(&catalog, "50001001", 2)?;
    basket.scan(&catalog, "50002002", 1)?;
    let cable_idx = basket.scan(&catalog, "50003003", 1)?;
    basket.apply_discount(cable_idx, 99)?;
    basket.scan(&catalog, "50004004", 1)?;
    basket.add_refund(&catalog, "50001001", 1)?;
    basket.record_age_check("50004004", Challenge25Outcome::VerifiedId, ts)?;

    let summary = basket.vat_summary()?;
    let due = summary.total().ok_or("VAT total overflow")?.gross_pence;
    let card_pence = 2_000;
    let cash_pence = (due - card_pence) + 250; // overpay cash by £2.50 to show exact change
    let receipt = basket.checkout(
        &[
            Tender::Card {
                amount_pence: card_pence,
            },
            Tender::Cash {
                tendered_pence: cash_pence,
            },
        ],
        ts,
    )?;

    journal.append(&JournalRecord::Sale(receipt.clone()))?;
    let reloaded = Journal::load_all(&journal_path)?;

    let escpos = encode_receipt("VANTRY RETAIL UK", &receipt);
    println!(
        "TX #{} complete: net {} + VAT {} = gross {} (card {}, cash {}, change {})",
        receipt.tx_id,
        format_gbp(receipt.total_net_pence),
        format_gbp(receipt.total_vat_pence),
        format_gbp(receipt.total_gross_pence),
        format_gbp(card_pence),
        format_gbp(cash_pence),
        format_gbp(receipt.change_pence),
    );
    for (rate, totals) in receipt.vat_summary.buckets() {
        println!(
            "  VAT {:>3}: net {:>7}  vat {:>6}  gross {:>7}",
            rate.label(),
            format_gbp(totals.net_pence),
            format_gbp(totals.vat_pence),
            format_gbp(totals.gross_pence),
        );
    }
    println!(
        "ESC/POS bytes: {} (init={}, bold={}, cut={})",
        escpos.len(),
        escpos.starts_with(ESC_INIT),
        escpos.windows(ESC_BOLD_ON.len()).any(|w| w == ESC_BOLD_ON),
        escpos.ends_with(GS_PARTIAL_CUT),
    );
    println!(
        "Journal verified: {} record(s) reloaded from {}",
        reloaded.len(),
        journal_path.display()
    );

    if custom_path.is_none() {
        let _ = std::fs::remove_file(&journal_path);
    }
    Ok(())
}
