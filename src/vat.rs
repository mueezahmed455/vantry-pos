pub type Pence = i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VatRate {
    Zero,
    Reduced,
    Standard,
}

impl VatRate {
    pub const fn bps(self) -> u128 {
        match self {
            Self::Zero => 0,
            Self::Reduced => 500,
            Self::Standard => 2_000,
        }
    }

    pub const fn code(self) -> char {
        match self {
            Self::Zero => 'Z',
            Self::Reduced => 'R',
            Self::Standard => 'S',
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::Reduced => "reduced",
            Self::Standard => "standard",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Zero => "0%",
            Self::Reduced => "5%",
            Self::Standard => "20%",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "zero" => Some(Self::Zero),
            "reduced" => Some(Self::Reduced),
            "standard" => Some(Self::Standard),
            _ => None,
        }
    }
}

/// Computes UK VAT from a net pence amount using integer half-up rounding in `u128`.
/// Negative net amounts (refunds) round symmetrically away from zero so refunds reverse the exact sale VAT.
pub fn vat_from_net(net_pence: Pence, rate: VatRate) -> Pence {
    let mag = net_pence.unsigned_abs() as u128;
    let vat_mag = (mag * rate.bps() + 5_000) / 10_000;
    let vat = vat_mag as i64;
    if net_pence < 0 { -vat } else { vat }
}

pub fn gross_from_net(net_pence: Pence, rate: VatRate) -> Option<Pence> {
    net_pence.checked_add(vat_from_net(net_pence, rate))
}

pub fn format_gbp(pence: Pence) -> String {
    let abs = pence.unsigned_abs();
    let sign = if pence < 0 { "-" } else { "" };
    format!("{sign}£{}.{:02}", abs / 100, abs % 100)
}

/// ASCII-safe money format for ESC/POS printers without a configured CP437/CP858 pound glyph.
pub fn format_gbp_ascii(pence: Pence) -> String {
    let abs = pence.unsigned_abs();
    let sign = if pence < 0 { "-" } else { "" };
    format!("{sign}GBP {}.{:02}", abs / 100, abs % 100)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VatTotals {
    pub net_pence: Pence,
    pub vat_pence: Pence,
    pub gross_pence: Pence,
}

impl VatTotals {
    fn add(&mut self, net: Pence, vat: Pence) -> Option<()> {
        let gross = net.checked_add(vat)?;
        self.net_pence = self.net_pence.checked_add(net)?;
        self.vat_pence = self.vat_pence.checked_add(vat)?;
        self.gross_pence = self.gross_pence.checked_add(gross)?;
        Some(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VatSummary {
    pub zero: VatTotals,
    pub reduced: VatTotals,
    pub standard: VatTotals,
}

impl VatSummary {
    pub fn add(&mut self, rate: VatRate, net_pence: Pence, vat_pence: Pence) -> Option<()> {
        match rate {
            VatRate::Zero => self.zero.add(net_pence, vat_pence),
            VatRate::Reduced => self.reduced.add(net_pence, vat_pence),
            VatRate::Standard => self.standard.add(net_pence, vat_pence),
        }
    }

    pub fn total(&self) -> Option<VatTotals> {
        let mut t = VatTotals::default();
        for (_, bucket) in self.buckets() {
            t.net_pence = t.net_pence.checked_add(bucket.net_pence)?;
            t.vat_pence = t.vat_pence.checked_add(bucket.vat_pence)?;
            t.gross_pence = t.gross_pence.checked_add(bucket.gross_pence)?;
        }
        Some(t)
    }

    pub const fn buckets(&self) -> [(VatRate, VatTotals); 3] {
        [
            (VatRate::Zero, self.zero),
            (VatRate::Reduced, self.reduced),
            (VatRate::Standard, self.standard),
        ]
    }
}
