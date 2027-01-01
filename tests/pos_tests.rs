use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use vantry_pos::escpos::{
    ESC_ALIGN_CENTER, ESC_ALIGN_LEFT, ESC_BOLD_OFF, ESC_BOLD_ON, ESC_INIT, GS_PARTIAL_CUT,
    encode_receipt,
};
use vantry_pos::journal::{Journal, JournalError, JournalRecord, crc32, format_frame, next_tx_id};
use vantry_pos::pos::{
    Basket, Catalog, Challenge25Outcome, PosError, Product, Tender,
};
use vantry_pos::vat::{VatRate, format_gbp, format_gbp_ascii, gross_from_net, vat_from_net};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_journal_path(tag: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "vantry-pos-test-{tag}-{}-{n}.jsonl",
        std::process::id()
    ))
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn test_catalog() -> Catalog {
    let mut c = Catalog::new();
    c.insert(Product {
        barcode: "ZERO-1".into(),
        name: "Wholemeal Bread".into(),
        unit_net_pence: 250,
        vat_rate: VatRate::Zero,
        min_age: None,
    });
    c.insert(Product {
        barcode: "RED-1".into(),
        name: "Child Car Seat".into(),
        unit_net_pence: 1_999,
        vat_rate: VatRate::Reduced,
        min_age: None,
    });
    c.insert(Product {
        barcode: "STD-1".into(),
        name: r#"USB "Pro" \ Cable"#.into(),
        unit_net_pence: 499,
        vat_rate: VatRate::Standard,
        min_age: None,
    });
    c.insert(Product {
        barcode: "AGE-18".into(),
        name: "Dry Cider".into(),
        unit_net_pence: 333,
        vat_rate: VatRate::Standard,
        min_age: Some(18),
    });
    c
}

#[test]
fn vat_half_up_rounding_edge_cases() {
    // Zero rate
    assert_eq!(vat_from_net(0, VatRate::Zero), 0);
    assert_eq!(vat_from_net(1, VatRate::Zero), 0);
    assert_eq!(vat_from_net(999, VatRate::Zero), 0);
    assert_eq!(vat_from_net(-500, VatRate::Zero), 0);

    // Reduced 5%: exact half-penny boundaries (10p * 5% = 0.5p -> 1p, 30p * 5% = 1.5p -> 2p)
    assert_eq!(vat_from_net(9, VatRate::Reduced), 0);
    assert_eq!(vat_from_net(10, VatRate::Reduced), 1);
    assert_eq!(vat_from_net(11, VatRate::Reduced), 1);
    assert_eq!(vat_from_net(29, VatRate::Reduced), 1);
    assert_eq!(vat_from_net(30, VatRate::Reduced), 2);
    assert_eq!(vat_from_net(1_999, VatRate::Reduced), 100);
    assert_eq!(vat_from_net(-10, VatRate::Reduced), -1);
    assert_eq!(vat_from_net(-30, VatRate::Reduced), -2);

    // Standard 20%: 0.4p down, 0.6p up
    assert_eq!(vat_from_net(2, VatRate::Standard), 0);
    assert_eq!(vat_from_net(3, VatRate::Standard), 1);
    assert_eq!(vat_from_net(5, VatRate::Standard), 1);
    assert_eq!(vat_from_net(7, VatRate::Standard), 1);
    assert_eq!(vat_from_net(8, VatRate::Standard), 2);
    assert_eq!(vat_from_net(12, VatRate::Standard), 2);
    assert_eq!(vat_from_net(13, VatRate::Standard), 3);
    assert_eq!(vat_from_net(333, VatRate::Standard), 67);
    assert_eq!(vat_from_net(499, VatRate::Standard), 100);
    assert_eq!(vat_from_net(-3, VatRate::Standard), -1);
    assert_eq!(vat_from_net(-333, VatRate::Standard), -67);

    // Gross helper and large-value overflow safety
    assert_eq!(gross_from_net(333, VatRate::Standard), Some(400));
    assert_eq!(gross_from_net(i64::MAX, VatRate::Standard), None);
    let large = 4_000_000_000_000_000_000i64;
    assert_eq!(vat_from_net(large, VatRate::Standard), 800_000_000_000_000_000);
    assert_eq!(vat_from_net(i64::MIN, VatRate::Zero), 0);

    // Formatting (no floats, no i64::MIN panic)
    assert_eq!(format_gbp(0), "£0.00");
    assert_eq!(format_gbp(5), "£0.05");
    assert_eq!(format_gbp(-123), "-£1.23");
    assert_eq!(format_gbp_ascii(1_234), "GBP 12.34");
    assert_eq!(format_gbp_ascii(-50), "-GBP 0.50");
    assert!(format_gbp(i64::MIN).starts_with("-£"));
}

#[test]
fn basket_validation_discount_and_refund_symmetry() {
    let catalog = test_catalog();
    let mut b = Basket::new(1, "c1");

    assert_eq!(b.checkout(&[], 100), Err(PosError::EmptyBasket));
    assert_eq!(b.scan(&catalog, "MISSING", 1), Err(PosError::UnknownBarcode("MISSING".into())));
    assert_eq!(b.scan(&catalog, "ZERO-1", 0), Err(PosError::InvalidQty));

    let i0 = b.scan(&catalog, "STD-1", 1).unwrap();
    let i0_merged = b.scan(&catalog, "STD-1", 1).unwrap();
    assert_eq!(i0, i0_merged);
    assert_eq!(b.lines()[0].qty, 2);

    assert_eq!(b.apply_discount(99, 10), Err(PosError::InvalidLineIndex(99)));
    assert_eq!(b.apply_discount(i0, -1), Err(PosError::InvalidDiscount));
    assert_eq!(b.apply_discount(i0, 999), Err(PosError::InvalidDiscount));
    b.apply_discount(i0, 900).unwrap();
    assert_eq!(b.set_qty(i0, 1), Err(PosError::InvalidDiscount));

    // Exact refund of an age-restricted item does not trigger Challenge-25.
    let mut refund_basket = Basket::new(2, "c1");
    refund_basket.add_refund(&catalog, "AGE-18", 1).unwrap();
    assert_eq!(
        refund_basket.checkout(&[Tender::Cash { tendered_pence: 100 }], 200),
        Err(PosError::UnexpectedTenderForRefund)
    );
    let receipt = refund_basket.checkout(&[], 200).unwrap();
    assert_eq!(receipt.total_net_pence, -333);
    assert_eq!(receipt.total_vat_pence, -67);
    assert_eq!(receipt.total_gross_pence, -400);
    assert_eq!(receipt.change_pence, 400);
}

#[test]
fn challenge_25_gate_blocks_verifies_and_refuses_with_audit_log() {
    let catalog = test_catalog();
    let mut b = Basket::new(10, "cashier-a");
    b.scan(&catalog, "ZERO-1", 1).unwrap();
    assert_eq!(
        b.record_age_check("ZERO-1", Challenge25Outcome::VerifiedId, 1000),
        Err(PosError::NotAgeRestricted("ZERO-1".into()))
    );

    b.scan(&catalog, "AGE-18", 1).unwrap();
    assert_eq!(
        b.checkout(&[Tender::Cash { tendered_pence: 1_000 }], 1001),
        Err(PosError::AgeCheckRequired {
            barcode: "AGE-18".into(),
            min_age: 18
        })
    );

    let refused_ev = b
        .record_age_check("AGE-18", Challenge25Outcome::Refused, 1002)
        .unwrap();
    assert_eq!(refused_ev.outcome, Challenge25Outcome::Refused);
    assert_eq!(refused_ev.timestamp_secs, 1002);
    assert_eq!(
        b.checkout(&[Tender::Cash { tendered_pence: 1_000 }], 1003),
        Err(PosError::AgeCheckRefused {
            barcode: "AGE-18".into()
        })
    );
    assert_eq!(b.compliance_log().len(), 1);

    // VerifiedId clears a new basket.
    let mut b_id = Basket::new(11, "cashier-a");
    b_id.scan(&catalog, "AGE-18", 1).unwrap();
    b_id.record_age_check("AGE-18", Challenge25Outcome::VerifiedId, 1010)
        .unwrap();
    let r1 = b_id
        .checkout(&[Tender::Card { amount_pence: 400 }], 1011)
        .unwrap();
    assert_eq!(r1.compliance_events.len(), 1);
    assert_eq!(r1.compliance_events[0].outcome, Challenge25Outcome::VerifiedId);

    // VisuallyOver25 also clears checkout.
    let mut b_vis = Basket::new(12, "cashier-b");
    b_vis.scan(&catalog, "AGE-18", 1).unwrap();
    b_vis
        .record_age_check("AGE-18", Challenge25Outcome::VisuallyOver25, 1020)
        .unwrap();
    let r2 = b_vis
        .checkout(&[Tender::Cash { tendered_pence: 500 }], 1021)
        .unwrap();
    assert_eq!(
        r2.compliance_events[0].outcome,
        Challenge25Outcome::VisuallyOver25
    );
    assert_eq!(r2.change_pence, 100);
}

#[test]
fn split_tender_change_and_rejections() {
    let catalog = test_catalog();
    let mut b = Basket::new(20, "c2");
    b.scan(&catalog, "ZERO-1", 1).unwrap(); // 250 net, 0 vat, 250 gross
    b.scan(&catalog, "RED-1", 1).unwrap(); // 1999 net, 100 vat, 2099 gross
    // total gross = 2349p

    assert_eq!(
        b.checkout(&[Tender::Cash { tendered_pence: 0 }], 500),
        Err(PosError::InvalidTender)
    );
    assert_eq!(
        b.checkout(&[Tender::Card { amount_pence: -10 }], 500),
        Err(PosError::InvalidTender)
    );
    assert_eq!(
        b.checkout(&[Tender::Card { amount_pence: 2_350 }], 500),
        Err(PosError::CardOverpayment {
            card_pence: 2_350,
            due_pence: 2_349
        })
    );
    assert_eq!(
        b.checkout(
            &[
                Tender::Card { amount_pence: 1_000 },
                Tender::Cash { tendered_pence: 1_000 },
            ],
            500
        ),
        Err(PosError::Underpayment {
            due_pence: 2_349,
            tendered_pence: 2_000,
            short_pence: 349
        })
    );

    let receipt = b
        .checkout(
            &[
                Tender::Card { amount_pence: 1_000 },
                Tender::Cash { tendered_pence: 2_000 },
            ],
            500,
        )
        .unwrap();
    assert_eq!(receipt.total_net_pence, 2_249);
    assert_eq!(receipt.total_vat_pence, 100);
    assert_eq!(receipt.total_gross_pence, 2_349);
    assert_eq!(receipt.change_pence, 651);
}

#[test]
fn escpos_emits_real_command_bytes_vat_summary_and_sanitizes() {
    let mut catalog = test_catalog();
    catalog.insert(Product {
        barcode: "CTRL-1".into(),
        name: "Evil\x1b@Item".into(),
        unit_net_pence: 100,
        vat_rate: VatRate::Standard,
        min_age: None,
    });
    let mut b = Basket::new(42, "cashier-09");
    b.scan(&catalog, "ZERO-1", 1).unwrap();
    b.scan(&catalog, "RED-1", 1).unwrap();
    b.scan(&catalog, "AGE-18", 1).unwrap();
    b.scan(&catalog, "CTRL-1", 1).unwrap();
    b.add_refund(&catalog, "ZERO-1", 1).unwrap();
    b.record_age_check("AGE-18", Challenge25Outcome::VerifiedId, 9000)
        .unwrap();

    let receipt = b
        .checkout(
            &[
                Tender::Card { amount_pence: 1_000 },
                Tender::Cash { tendered_pence: 2_000 },
            ],
            9001,
        )
        .unwrap();

    let bytes = encode_receipt("VANTRY UK", &receipt);
    assert!(bytes.starts_with(ESC_INIT));
    assert!(contains_bytes(&bytes, ESC_ALIGN_CENTER));
    assert!(contains_bytes(&bytes, ESC_ALIGN_LEFT));
    assert!(contains_bytes(&bytes, ESC_BOLD_ON));
    assert!(contains_bytes(&bytes, ESC_BOLD_OFF));
    assert!(bytes.ends_with(GS_PARTIAL_CUT));

    // Only the leading ESC @ init should appear; injected \x1b@ in product name must be stripped.
    let init_count = bytes.windows(ESC_INIT.len()).filter(|w| *w == ESC_INIT).count();
    assert_eq!(init_count, 1);

    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("UK VAT SUMMARY"));
    assert!(text.contains("5%"));
    assert!(text.contains("20%"));
    assert!(text.contains("TOT"));
    assert!(text.contains("CARD"));
    assert!(text.contains("CASH"));
    assert!(text.contains("CHANGE"));
    assert!(text.contains("[REFUND]"));
    assert!(text.contains("CHALLENGE-25 VERIFIED ID (AGE-18)"));
    assert!(text.contains("Evil@Item"));
}

#[test]
fn journal_crc32_roundtrip_and_corruption_rejection() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

    let path = temp_journal_path("roundtrip");
    assert_eq!(Journal::load_all(&path).unwrap(), Vec::new());
    assert_eq!(next_tx_id(&[]), 1);

    let catalog = test_catalog();
    let mut b1 = Basket::new(1, "cashier-1");
    b1.scan(&catalog, "AGE-18", 1).unwrap();
    let ev = b1
        .record_age_check("AGE-18", Challenge25Outcome::Refused, 1700000001)
        .unwrap();

    let mut b2 = Basket::new(2, "cashier-\"2\"");
    b2.scan(&catalog, "STD-1", 1).unwrap();
    b2.scan(&catalog, "AGE-18", 1).unwrap();
    b2.record_age_check("AGE-18", Challenge25Outcome::VerifiedId, 1700000010)
        .unwrap();
    let receipt = b2
        .checkout(&[Tender::Card { amount_pence: 999 }], 1700000011)
        .unwrap();

    {
        let mut journal = Journal::open(&path).unwrap();
        journal.append(&JournalRecord::Compliance(ev.clone())).unwrap();
        journal.append(&JournalRecord::Sale(receipt.clone())).unwrap();
    }

    let reloaded = Journal::load_all(&path).unwrap();
    assert_eq!(
        reloaded,
        vec![JournalRecord::Compliance(ev), JournalRecord::Sale(receipt.clone())]
    );
    assert_eq!(next_tx_id(&reloaded), 3);

    // Corrupt a byte inside the payload without updating CRC32.
    let raw = fs::read_to_string(&path).unwrap();
    let tampered = raw.replacen("verified_id", "Tampered_id", 1);
    assert_ne!(raw, tampered);
    fs::write(&path, &tampered).unwrap();
    assert!(matches!(
        Journal::load_all(&path),
        Err(JournalError::CorruptFrame { line: 2, .. })
    ));

    // Malformed prefix.
    fs::write(&path, "notacrc {\"kind\":\"compliance\"}\n").unwrap();
    assert!(matches!(
        Journal::load_all(&path),
        Err(JournalError::MalformedFrame { line: 1, .. })
    ));

    // Valid CRC32 over JSON with tampered total must fail consistency check.
    let valid_line = format_frame(&JournalRecord::Sale(receipt));
    let (_, json) = valid_line.trim_end().split_once(' ').unwrap();
    let tampered_json = json.replace("\"total_gross_pence\":999", "\"total_gross_pence\":100");
    let tampered_frame = format!("{:08x} {tampered_json}\n", crc32(tampered_json.as_bytes()));
    fs::write(&path, tampered_frame).unwrap();
    assert!(matches!(
        Journal::load_all(&path),
        Err(JournalError::MalformedFrame { line: 1, .. })
    ));

    // Valid CRC32 over JSON containing a float must be rejected.
    let float_json = r#"{"kind":"sale","tx_id":1.5}"#;
    fs::write(
        &path,
        format!("{:08x} {float_json}\n", crc32(float_json.as_bytes())),
    )
    .unwrap();
    assert!(matches!(
        Journal::load_all(&path),
        Err(JournalError::MalformedFrame { line: 1, .. })
    ));

    let _ = fs::remove_file(&path);
}
