use crate::pos::{Receipt, Tender};
use crate::vat::{Pence, format_gbp_ascii};

pub const ESC_INIT: &[u8] = &[0x1B, 0x40];
pub const ESC_BOLD_ON: &[u8] = &[0x1B, 0x45, 0x01];
pub const ESC_BOLD_OFF: &[u8] = &[0x1B, 0x45, 0x00];
pub const ESC_ALIGN_LEFT: &[u8] = &[0x1B, 0x61, 0x00];
pub const ESC_ALIGN_CENTER: &[u8] = &[0x1B, 0x61, 0x01];
pub const ESC_ALIGN_RIGHT: &[u8] = &[0x1B, 0x61, 0x02];
pub const GS_PARTIAL_CUT: &[u8] = &[0x1D, 0x56, 0x01];

const WIDTH: usize = 42;

pub fn encode_receipt(store_name: &str, receipt: &Receipt) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(ESC_INIT);

    out.extend_from_slice(ESC_ALIGN_CENTER);
    out.extend_from_slice(ESC_BOLD_ON);
    push_line(&mut out, &sanitize(store_name));
    out.extend_from_slice(ESC_BOLD_OFF);
    push_line(&mut out, &format!("TX #{}  TS {}", receipt.tx_id, receipt.timestamp_secs));
    push_line(&mut out, &format!("CASHIER: {}", sanitize(&receipt.cashier_id)));
    push_rule(&mut out, '-');

    out.extend_from_slice(ESC_ALIGN_LEFT);
    for line in &receipt.lines {
        let tag = if line.is_refund { " [REFUND]" } else { "" };
        let header = format!("{}{}", sanitize(&line.name), tag);
        let code = line.vat_rate.code();
        let gross = line
            .line_gross_pence()
            .map(format_gbp_ascii)
            .unwrap_or_else(|_| "ERR".to_string());
        push_line(&mut out, &header);
        let detail = format!(
            "  {} x {} [{}]",
            line.qty,
            format_gbp_ascii(line.unit_net_pence),
            code
        );
        push_pair(&mut out, &detail, &gross);
        if line.discount_pence > 0 {
            push_pair(
                &mut out,
                "  DISCOUNT (NET)",
                &format!("-{}", format_gbp_ascii(line.discount_pence)),
            );
        }
    }

    push_rule(&mut out, '-');
    out.extend_from_slice(ESC_BOLD_ON);
    let total_label = if receipt.total_gross_pence < 0 {
        "REFUND TOTAL"
    } else {
        "TOTAL"
    };
    push_pair(
        &mut out,
        total_label,
        &format_gbp_ascii(receipt.total_gross_pence),
    );
    out.extend_from_slice(ESC_BOLD_OFF);

    for tender in &receipt.tenders {
        match *tender {
            Tender::Card { amount_pence } => {
                push_pair(&mut out, "CARD", &format_gbp_ascii(amount_pence));
            }
            Tender::Cash { tendered_pence } => {
                push_pair(&mut out, "CASH", &format_gbp_ascii(tendered_pence));
            }
        }
    }
    let change_label = if receipt.total_gross_pence < 0 {
        "REFUND DUE"
    } else {
        "CHANGE"
    };
    push_pair(&mut out, change_label, &format_gbp_ascii(receipt.change_pence));

    push_rule(&mut out, '-');
    push_line(&mut out, "UK VAT SUMMARY");
    push_line(&mut out, &format!("{:<5} {:>11} {:>11} {:>12}", "RATE", "NET", "VAT", "GROSS"));
    for (rate, totals) in receipt.vat_summary.buckets() {
        if totals.net_pence != 0 || totals.vat_pence != 0 || totals.gross_pence != 0 {
            push_vat_row(&mut out, rate.label(), totals.net_pence, totals.vat_pence, totals.gross_pence);
        }
    }
    push_vat_row(
        &mut out,
        "TOT",
        receipt.total_net_pence,
        receipt.total_vat_pence,
        receipt.total_gross_pence,
    );

    if !receipt.compliance_events.is_empty() {
        push_rule(&mut out, '-');
        for ev in &receipt.compliance_events {
            push_line(
                &mut out,
                &format!("CHALLENGE-25 {} ({})", ev.outcome.label(), sanitize(&ev.barcode)),
            );
        }
    }

    push_rule(&mut out, '=');
    out.extend_from_slice(ESC_ALIGN_CENTER);
    push_line(&mut out, "THANK YOU");
    out.extend_from_slice(ESC_ALIGN_LEFT);
    out.extend_from_slice(b"\n\n");
    out.extend_from_slice(GS_PARTIAL_CUT);
    out
}

fn push_vat_row(out: &mut Vec<u8>, label: &str, net: Pence, vat: Pence, gross: Pence) {
    let row = format!(
        "{:<5} {:>11} {:>11} {:>12}",
        label,
        format_gbp_ascii(net),
        format_gbp_ascii(vat),
        format_gbp_ascii(gross),
    );
    push_line(out, &row);
}

fn push_pair(out: &mut Vec<u8>, left: &str, right: &str) {
    if left.len() + right.len() + 1 >= WIDTH {
        push_line(out, left);
        push_line(out, &format!("{right:>WIDTH$}"));
        return;
    }
    let pad = WIDTH - left.len() - right.len();
    out.extend_from_slice(left.as_bytes());
    out.extend(std::iter::repeat_n(b' ', pad));
    out.extend_from_slice(right.as_bytes());
    out.push(b'\n');
}

fn push_rule(out: &mut Vec<u8>, ch: char) {
    out.extend(std::iter::repeat_n(ch as u8, WIDTH));
    out.push(b'\n');
}

fn push_line(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(text.as_bytes());
    out.push(b'\n');
}

/// Strips control bytes and replaces non-ASCII so product names cannot inject ESC/POS commands.
fn sanitize(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c.is_ascii() { c } else { '?' })
        .collect()
}
