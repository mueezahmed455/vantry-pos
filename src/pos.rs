use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::vat::{Pence, VatRate, VatSummary, vat_from_net};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Product {
    pub barcode: String,
    pub name: String,
    pub unit_net_pence: Pence,
    pub vat_rate: VatRate,
    pub min_age: Option<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    items: BTreeMap<String, Product>,
}

impl Catalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, product: Product) {
        self.items.insert(product.barcode.clone(), product);
    }

    pub fn lookup(&self, barcode: &str) -> Option<&Product> {
        self.items.get(barcode)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineItem {
    pub barcode: String,
    pub name: String,
    pub unit_net_pence: Pence,
    pub vat_rate: VatRate,
    pub min_age: Option<u8>,
    pub qty: u32,
    pub discount_pence: Pence,
    pub is_refund: bool,
}

impl LineItem {
    fn base_net(&self) -> Result<Pence, PosError> {
        let net = i128::from(self.unit_net_pence)
            .checked_mul(i128::from(self.qty))
            .ok_or(PosError::ArithmeticOverflow)?;
        i64::try_from(net).map_err(|_| PosError::ArithmeticOverflow)
    }

    pub fn line_net_pence(&self) -> Result<Pence, PosError> {
        let discounted = self
            .base_net()?
            .checked_sub(self.discount_pence)
            .ok_or(PosError::ArithmeticOverflow)?;
        if self.is_refund {
            discounted.checked_neg().ok_or(PosError::ArithmeticOverflow)
        } else {
            Ok(discounted)
        }
    }

    pub fn line_vat_pence(&self) -> Result<Pence, PosError> {
        Ok(vat_from_net(self.line_net_pence()?, self.vat_rate))
    }

    pub fn line_gross_pence(&self) -> Result<Pence, PosError> {
        let net = self.line_net_pence()?;
        let vat = vat_from_net(net, self.vat_rate);
        net.checked_add(vat).ok_or(PosError::ArithmeticOverflow)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Challenge25Outcome {
    VerifiedId,
    VisuallyOver25,
    Refused,
}

impl Challenge25Outcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VerifiedId => "verified_id",
            Self::VisuallyOver25 => "visually_over_25",
            Self::Refused => "refused",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::VerifiedId => "VERIFIED ID",
            Self::VisuallyOver25 => "VISUALLY OVER 25",
            Self::Refused => "REFUSED",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "verified_id" => Some(Self::VerifiedId),
            "visually_over_25" => Some(Self::VisuallyOver25),
            "refused" => Some(Self::Refused),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComplianceEvent {
    pub timestamp_secs: u64,
    pub tx_id: u64,
    pub cashier_id: String,
    pub barcode: String,
    pub min_age: u8,
    pub outcome: Challenge25Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tender {
    Cash { tendered_pence: Pence },
    Card { amount_pence: Pence },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub tx_id: u64,
    pub timestamp_secs: u64,
    pub cashier_id: String,
    pub lines: Vec<LineItem>,
    pub vat_summary: VatSummary,
    pub total_net_pence: Pence,
    pub total_vat_pence: Pence,
    pub total_gross_pence: Pence,
    pub tenders: Vec<Tender>,
    pub change_pence: Pence,
    pub compliance_events: Vec<ComplianceEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PosError {
    UnknownBarcode(String),
    InvalidQty,
    InvalidPrice,
    InvalidLineIndex(usize),
    InvalidDiscount,
    EmptyBasket,
    NotAgeRestricted(String),
    AgeCheckRequired {
        barcode: String,
        min_age: u8,
    },
    AgeCheckRefused {
        barcode: String,
    },
    InvalidTender,
    CardOverpayment {
        card_pence: Pence,
        due_pence: Pence,
    },
    Underpayment {
        due_pence: Pence,
        tendered_pence: Pence,
        short_pence: Pence,
    },
    UnexpectedTenderForRefund,
    ArithmeticOverflow,
}

impl fmt::Display for PosError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBarcode(bc) => write!(f, "unknown barcode: {bc}"),
            Self::InvalidQty => write!(f, "quantity must be greater than zero"),
            Self::InvalidPrice => write!(f, "unit price must be non-negative"),
            Self::InvalidLineIndex(i) => write!(f, "invalid line index: {i}"),
            Self::InvalidDiscount => write!(f, "discount must be within 0..=line net"),
            Self::EmptyBasket => write!(f, "cannot checkout an empty basket"),
            Self::NotAgeRestricted(bc) => write!(f, "item is not age-restricted: {bc}"),
            Self::AgeCheckRequired { barcode, min_age } => {
                write!(f, "Challenge-25 check required for {barcode} (min age {min_age})")
            }
            Self::AgeCheckRefused { barcode } => {
                write!(f, "sale blocked: Challenge-25 refused for {barcode}")
            }
            Self::InvalidTender => write!(f, "tender amount must be greater than zero"),
            Self::CardOverpayment {
                card_pence,
                due_pence,
            } => write!(
                f,
                "card tender ({card_pence}p) exceeds amount due ({due_pence}p)"
            ),
            Self::Underpayment {
                due_pence,
                tendered_pence,
                short_pence,
            } => write!(
                f,
                "underpayment: due {due_pence}p, tendered {tendered_pence}p, short {short_pence}p"
            ),
            Self::UnexpectedTenderForRefund => {
                write!(f, "positive tenders are not allowed for zero or refund totals")
            }
            Self::ArithmeticOverflow => write!(f, "integer arithmetic overflow"),
        }
    }
}

impl std::error::Error for PosError {}

#[derive(Debug, Clone)]
pub struct Basket {
    pub tx_id: u64,
    pub cashier_id: String,
    lines: Vec<LineItem>,
    compliance_log: Vec<ComplianceEvent>,
}

impl Basket {
    pub fn new(tx_id: u64, cashier_id: impl Into<String>) -> Self {
        Self {
            tx_id,
            cashier_id: cashier_id.into(),
            lines: Vec::new(),
            compliance_log: Vec::new(),
        }
    }

    pub fn scan(&mut self, catalog: &Catalog, barcode: &str, qty: u32) -> Result<usize, PosError> {
        self.add_item(catalog, barcode, qty, false)
    }

    pub fn add_refund(
        &mut self,
        catalog: &Catalog,
        barcode: &str,
        qty: u32,
    ) -> Result<usize, PosError> {
        self.add_item(catalog, barcode, qty, true)
    }

    fn add_item(
        &mut self,
        catalog: &Catalog,
        barcode: &str,
        qty: u32,
        is_refund: bool,
    ) -> Result<usize, PosError> {
        if qty == 0 {
            return Err(PosError::InvalidQty);
        }
        let product = catalog
            .lookup(barcode)
            .ok_or_else(|| PosError::UnknownBarcode(barcode.to_string()))?;
        if product.unit_net_pence < 0 {
            return Err(PosError::InvalidPrice);
        }

        if let Some((idx, existing)) = self
            .lines
            .iter_mut()
            .enumerate()
            .find(|(_, l)| l.barcode == barcode && l.is_refund == is_refund && l.discount_pence == 0)
        {
            existing.qty = existing
                .qty
                .checked_add(qty)
                .ok_or(PosError::ArithmeticOverflow)?;
            existing.base_net()?;
            return Ok(idx);
        }

        let item = LineItem {
            barcode: product.barcode.clone(),
            name: product.name.clone(),
            unit_net_pence: product.unit_net_pence,
            vat_rate: product.vat_rate,
            min_age: product.min_age,
            qty,
            discount_pence: 0,
            is_refund,
        };
        item.base_net()?;
        self.lines.push(item);
        Ok(self.lines.len() - 1)
    }

    pub fn set_qty(&mut self, index: usize, qty: u32) -> Result<(), PosError> {
        if qty == 0 {
            return Err(PosError::InvalidQty);
        }
        let line = self
            .lines
            .get_mut(index)
            .ok_or(PosError::InvalidLineIndex(index))?;
        let old_qty = line.qty;
        line.qty = qty;
        let base = match line.base_net() {
            Ok(b) => b,
            Err(e) => {
                line.qty = old_qty;
                return Err(e);
            }
        };
        if line.discount_pence > base {
            line.qty = old_qty;
            return Err(PosError::InvalidDiscount);
        }
        Ok(())
    }

    pub fn apply_discount(&mut self, index: usize, discount_net_pence: Pence) -> Result<(), PosError> {
        let line = self
            .lines
            .get_mut(index)
            .ok_or(PosError::InvalidLineIndex(index))?;
        let base = line.base_net()?;
        if discount_net_pence < 0 || discount_net_pence > base {
            return Err(PosError::InvalidDiscount);
        }
        line.discount_pence = discount_net_pence;
        Ok(())
    }

    pub fn lines(&self) -> &[LineItem] {
        &self.lines
    }

    pub fn compliance_log(&self) -> &[ComplianceEvent] {
        &self.compliance_log
    }

    pub fn vat_summary(&self) -> Result<VatSummary, PosError> {
        compute_vat_summary(&self.lines)
    }

    pub fn record_age_check(
        &mut self,
        barcode: &str,
        outcome: Challenge25Outcome,
        timestamp_secs: u64,
    ) -> Result<ComplianceEvent, PosError> {
        let min_age = self
            .lines
            .iter()
            .filter(|l| !l.is_refund && l.barcode == barcode)
            .filter_map(|l| l.min_age)
            .max()
            .ok_or_else(|| PosError::NotAgeRestricted(barcode.to_string()))?;

        let event = ComplianceEvent {
            timestamp_secs,
            tx_id: self.tx_id,
            cashier_id: self.cashier_id.clone(),
            barcode: barcode.to_string(),
            min_age,
            outcome,
        };
        self.compliance_log.push(event.clone());
        Ok(event)
    }

    pub fn checkout(&self, tenders: &[Tender], timestamp_secs: u64) -> Result<Receipt, PosError> {
        if self.lines.is_empty() {
            return Err(PosError::EmptyBasket);
        }

        let mut checked_barcodes = BTreeSet::new();
        for line in &self.lines {
            if line.is_refund {
                continue;
            }
            if let Some(min_age) = line.min_age
                && checked_barcodes.insert(line.barcode.as_str())
            {
                let latest = self
                    .compliance_log
                    .iter()
                    .rev()
                    .find(|e| e.barcode == line.barcode);
                match latest {
                    None => {
                        return Err(PosError::AgeCheckRequired {
                            barcode: line.barcode.clone(),
                            min_age,
                        });
                    }
                    Some(e) if e.outcome == Challenge25Outcome::Refused => {
                        return Err(PosError::AgeCheckRefused {
                            barcode: line.barcode.clone(),
                        });
                    }
                    Some(_) => {}
                }
            }
        }

        let vat_summary = compute_vat_summary(&self.lines)?;
        let total = vat_summary.total().ok_or(PosError::ArithmeticOverflow)?;
        let change_pence = settle_tenders(total.gross_pence, tenders)?;

        Ok(Receipt {
            tx_id: self.tx_id,
            timestamp_secs,
            cashier_id: self.cashier_id.clone(),
            lines: self.lines.clone(),
            vat_summary,
            total_net_pence: total.net_pence,
            total_vat_pence: total.vat_pence,
            total_gross_pence: total.gross_pence,
            tenders: tenders.to_vec(),
            change_pence,
            compliance_events: self.compliance_log.clone(),
        })
    }
}

pub fn compute_vat_summary(lines: &[LineItem]) -> Result<VatSummary, PosError> {
    let mut summary = VatSummary::default();
    for line in lines {
        let net = line.line_net_pence()?;
        let vat = vat_from_net(net, line.vat_rate);
        summary
            .add(line.vat_rate, net, vat)
            .ok_or(PosError::ArithmeticOverflow)?;
    }
    Ok(summary)
}

fn settle_tenders(due_pence: Pence, tenders: &[Tender]) -> Result<Pence, PosError> {
    if due_pence <= 0 {
        if !tenders.is_empty() {
            return Err(PosError::UnexpectedTenderForRefund);
        }
        return due_pence.checked_neg().ok_or(PosError::ArithmeticOverflow);
    }

    let mut card_total: Pence = 0;
    let mut cash_total: Pence = 0;
    for tender in tenders {
        match *tender {
            Tender::Card { amount_pence } => {
                if amount_pence <= 0 {
                    return Err(PosError::InvalidTender);
                }
                card_total = card_total
                    .checked_add(amount_pence)
                    .ok_or(PosError::ArithmeticOverflow)?;
            }
            Tender::Cash { tendered_pence } => {
                if tendered_pence <= 0 {
                    return Err(PosError::InvalidTender);
                }
                cash_total = cash_total
                    .checked_add(tendered_pence)
                    .ok_or(PosError::ArithmeticOverflow)?;
            }
        }
    }

    if card_total > due_pence {
        return Err(PosError::CardOverpayment {
            card_pence: card_total,
            due_pence,
        });
    }

    let tendered = card_total
        .checked_add(cash_total)
        .ok_or(PosError::ArithmeticOverflow)?;
    if tendered < due_pence {
        return Err(PosError::Underpayment {
            due_pence,
            tendered_pence: tendered,
            short_pence: due_pence - tendered,
        });
    }

    Ok(tendered - due_pence)
}
