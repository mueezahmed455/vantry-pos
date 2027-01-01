use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use crate::pos::{
    Challenge25Outcome, ComplianceEvent, LineItem, Receipt, Tender, compute_vat_summary,
};
use crate::vat::{Pence, VatRate};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalRecord {
    Sale(Receipt),
    Compliance(ComplianceEvent),
}

#[derive(Debug)]
pub enum JournalError {
    Io(std::io::Error),
    MalformedFrame { line: usize, reason: String },
    CorruptFrame { line: usize, expected: u32, actual: u32 },
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "journal I/O error: {e}"),
            Self::MalformedFrame { line, reason } => {
                write!(f, "malformed journal frame on line {line}: {reason}")
            }
            Self::CorruptFrame {
                line,
                expected,
                actual,
            } => write!(
                f,
                "corrupt journal frame on line {line}: crc expected {expected:08x}, got {actual:08x}"
            ),
        }
    }
}

impl std::error::Error for JournalError {}

impl From<std::io::Error> for JournalError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// IEEE 802.3 CRC32 (polynomial 0xEDB8_8320).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn format_frame(record: &JournalRecord) -> String {
    let payload = serialize_record(record);
    let checksum = crc32(payload.as_bytes());
    format!("{checksum:08x} {payload}\n")
}

pub struct Journal {
    path: PathBuf,
    file: File,
}

impl Journal {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, JournalError> {
        let path = path.into();
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self { path, file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, record: &JournalRecord) -> Result<(), JournalError> {
        let frame = format_frame(record);
        self.file.write_all(frame.as_bytes())?;
        self.file.flush()?;
        self.file.sync_data()?;
        Ok(())
    }

    pub fn load_all(path: &Path) -> Result<Vec<JournalRecord>, JournalError> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        let mut records = Vec::new();
        for (idx, line_res) in reader.lines().enumerate() {
            let line_no = idx + 1;
            let line = line_res?;
            records.push(parse_frame(&line, line_no)?);
        }
        Ok(records)
    }
}

pub fn next_tx_id(records: &[JournalRecord]) -> u64 {
    records
        .iter()
        .map(|r| match r {
            JournalRecord::Sale(s) => s.tx_id,
            JournalRecord::Compliance(c) => c.tx_id,
        })
        .max()
        .map_or(1, |m| m.saturating_add(1))
}

fn parse_frame(line: &str, line_no: usize) -> Result<JournalRecord, JournalError> {
    let (crc_hex, payload) = line.split_once(' ').ok_or_else(|| JournalError::MalformedFrame {
        line: line_no,
        reason: "missing CRC32 delimiter".to_string(),
    })?;
    if crc_hex.len() != 8 || !crc_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(JournalError::MalformedFrame {
            line: line_no,
            reason: "CRC32 prefix must be 8 hex digits".to_string(),
        });
    }
    let expected = u32::from_str_radix(crc_hex, 16).map_err(|e| JournalError::MalformedFrame {
        line: line_no,
        reason: e.to_string(),
    })?;
    let actual = crc32(payload.as_bytes());
    if actual != expected {
        return Err(JournalError::CorruptFrame {
            line: line_no,
            expected,
            actual,
        });
    }
    let val = JsonParser::new(payload)
        .parse()
        .map_err(|reason| JournalError::MalformedFrame {
            line: line_no,
            reason,
        })?;
    deserialize_record(&val).map_err(|reason| JournalError::MalformedFrame {
        line: line_no,
        reason,
    })
}

fn serialize_record(record: &JournalRecord) -> String {
    let mut s = String::with_capacity(256);
    match record {
        JournalRecord::Compliance(ev) => {
            s.push_str(r#"{"kind":"compliance","event":"#);
            write_compliance(&mut s, ev);
            s.push('}');
        }
        JournalRecord::Sale(r) => {
            s.push_str(r#"{"kind":"sale","tx_id":"#);
            let _ = write!(s, r#"{},"timestamp_secs":{},"cashier_id":"#, r.tx_id, r.timestamp_secs);
            write_json_str(&mut s, &r.cashier_id);
            s.push_str(r#","lines":["#);
            for (i, line) in r.lines.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                write_line(&mut s, line);
            }
            let _ = write!(
                s,
                r#"],"total_net_pence":{},"total_vat_pence":{},"total_gross_pence":{},"change_pence":{},"tenders":["#,
                r.total_net_pence, r.total_vat_pence, r.total_gross_pence, r.change_pence
            );
            for (i, t) in r.tenders.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                match *t {
                    Tender::Cash { tendered_pence } => {
                        let _ = write!(s, r#"{{"type":"cash","amount_pence":{tendered_pence}}}"#);
                    }
                    Tender::Card { amount_pence } => {
                        let _ = write!(s, r#"{{"type":"card","amount_pence":{amount_pence}}}"#);
                    }
                }
            }
            s.push_str(r#"],"compliance_events":["#);
            for (i, ev) in r.compliance_events.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                write_compliance(&mut s, ev);
            }
            s.push_str("]}");
        }
    }
    s
}

fn write_line(s: &mut String, line: &LineItem) {
    s.push_str(r#"{"barcode":"#);
    write_json_str(s, &line.barcode);
    s.push_str(r#","name":"#);
    write_json_str(s, &line.name);
    let _ = write!(
        s,
        r#","unit_net_pence":{},"vat_rate":"{}","min_age":"#,
        line.unit_net_pence,
        line.vat_rate.as_str()
    );
    match line.min_age {
        Some(age) => {
            let _ = write!(s, "{age}");
        }
        None => s.push_str("null"),
    }
    let _ = write!(
        s,
        r#","qty":{},"discount_pence":{},"is_refund":{}}}"#,
        line.qty, line.discount_pence, line.is_refund
    );
}

fn write_compliance(s: &mut String, ev: &ComplianceEvent) {
    let _ = write!(
        s,
        r#"{{"timestamp_secs":{},"tx_id":{},"cashier_id":"#,
        ev.timestamp_secs, ev.tx_id
    );
    write_json_str(s, &ev.cashier_id);
    s.push_str(r#","barcode":"#);
    write_json_str(s, &ev.barcode);
    let _ = write!(
        s,
        r#","min_age":{},"outcome":"{}"}}"#,
        ev.min_age,
        ev.outcome.as_str()
    );
}

fn write_json_str(s: &mut String, val: &str) {
    s.push('"');
    for ch in val.chars() {
        match ch {
            '"' => s.push_str(r#"\""#),
            '\\' => s.push_str(r#"\\"#),
            '\x08' => s.push_str(r#"\b"#),
            '\x0C' => s.push_str(r#"\f"#),
            '\n' => s.push_str(r#"\n"#),
            '\r' => s.push_str(r#"\r"#),
            '\t' => s.push_str(r#"\t"#),
            c if (c as u32) < 0x20 => {
                let _ = write!(s, r#"\u{:04x}"#, c as u32);
            }
            c => s.push(c),
        }
    }
    s.push('"');
}

fn deserialize_record(val: &JsonValue) -> Result<JournalRecord, String> {
    let obj = val.as_obj()?;
    match req_str(obj, "kind")? {
        "compliance" => {
            let ev_obj = obj
                .get("event")
                .ok_or("missing field 'event'")?
                .as_obj()?;
            Ok(JournalRecord::Compliance(decode_compliance(ev_obj)?))
        }
        "sale" => {
            let tx_id = req_u64(obj, "tx_id")?;
            let timestamp_secs = req_u64(obj, "timestamp_secs")?;
            let cashier_id = req_str(obj, "cashier_id")?.to_string();
            let lines = req_arr(obj, "lines")?
                .iter()
                .map(|v| decode_line(v.as_obj()?))
                .collect::<Result<Vec<_>, _>>()?;
            let tenders = req_arr(obj, "tenders")?
                .iter()
                .map(|v| decode_tender(v.as_obj()?))
                .collect::<Result<Vec<_>, _>>()?;
            let compliance_events = req_arr(obj, "compliance_events")?
                .iter()
                .map(|v| decode_compliance(v.as_obj()?))
                .collect::<Result<Vec<_>, _>>()?;

            let stored_net = req_i64(obj, "total_net_pence")?;
            let stored_vat = req_i64(obj, "total_vat_pence")?;
            let stored_gross = req_i64(obj, "total_gross_pence")?;
            let change_pence = req_i64(obj, "change_pence")?;

            let vat_summary = compute_vat_summary(&lines).map_err(|e| e.to_string())?;
            let total = vat_summary.total().ok_or("VAT summary overflow")?;
            if total.net_pence != stored_net
                || total.vat_pence != stored_vat
                || total.gross_pence != stored_gross
            {
                return Err("stored totals do not match recomputed line totals".to_string());
            }

            Ok(JournalRecord::Sale(Receipt {
                tx_id,
                timestamp_secs,
                cashier_id,
                lines,
                vat_summary,
                total_net_pence: total.net_pence,
                total_vat_pence: total.vat_pence,
                total_gross_pence: total.gross_pence,
                tenders,
                change_pence,
                compliance_events,
            }))
        }
        other => Err(format!("unknown record kind: {other}")),
    }
}

fn decode_line(obj: &BTreeMap<String, JsonValue>) -> Result<LineItem, String> {
    let min_age = match obj.get("min_age").ok_or("missing field 'min_age'")? {
        JsonValue::Null => None,
        JsonValue::Int(n) => Some(u8::try_from(*n).map_err(|_| "min_age out of range")?),
        _ => return Err("min_age must be integer or null".to_string()),
    };
    let vat_rate_str = req_str(obj, "vat_rate")?;
    let vat_rate =
        VatRate::parse(vat_rate_str).ok_or_else(|| format!("unknown vat_rate: {vat_rate_str}"))?;
    let qty = u32::try_from(req_i64(obj, "qty")?).map_err(|_| "qty out of range")?;
    Ok(LineItem {
        barcode: req_str(obj, "barcode")?.to_string(),
        name: req_str(obj, "name")?.to_string(),
        unit_net_pence: req_i64(obj, "unit_net_pence")?,
        vat_rate,
        min_age,
        qty,
        discount_pence: req_i64(obj, "discount_pence")?,
        is_refund: req_bool(obj, "is_refund")?,
    })
}

fn decode_tender(obj: &BTreeMap<String, JsonValue>) -> Result<Tender, String> {
    let amount_pence = req_i64(obj, "amount_pence")?;
    match req_str(obj, "type")? {
        "cash" => Ok(Tender::Cash {
            tendered_pence: amount_pence,
        }),
        "card" => Ok(Tender::Card { amount_pence }),
        other => Err(format!("unknown tender type: {other}")),
    }
}

fn decode_compliance(obj: &BTreeMap<String, JsonValue>) -> Result<ComplianceEvent, String> {
    let min_age = u8::try_from(req_i64(obj, "min_age")?).map_err(|_| "min_age out of range")?;
    let outcome_str = req_str(obj, "outcome")?;
    let outcome = Challenge25Outcome::parse(outcome_str)
        .ok_or_else(|| format!("unknown compliance outcome: {outcome_str}"))?;
    Ok(ComplianceEvent {
        timestamp_secs: req_u64(obj, "timestamp_secs")?,
        tx_id: req_u64(obj, "tx_id")?,
        cashier_id: req_str(obj, "cashier_id")?.to_string(),
        barcode: req_str(obj, "barcode")?.to_string(),
        min_age,
        outcome,
    })
}

fn req_str<'a>(obj: &'a BTreeMap<String, JsonValue>, key: &str) -> Result<&'a str, String> {
    match obj.get(key).ok_or_else(|| format!("missing field '{key}'"))? {
        JsonValue::Str(s) => Ok(s.as_str()),
        _ => Err(format!("field '{key}' must be a string")),
    }
}

fn req_i64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Pence, String> {
    match obj.get(key).ok_or_else(|| format!("missing field '{key}'"))? {
        JsonValue::Int(n) => Ok(*n),
        _ => Err(format!("field '{key}' must be an integer")),
    }
}

fn req_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, String> {
    let n = req_i64(obj, key)?;
    u64::try_from(n).map_err(|_| format!("field '{key}' must be non-negative"))
}

fn req_bool(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<bool, String> {
    match obj.get(key).ok_or_else(|| format!("missing field '{key}'"))? {
        JsonValue::Bool(b) => Ok(*b),
        _ => Err(format!("field '{key}' must be a boolean")),
    }
}

fn req_arr<'a>(obj: &'a BTreeMap<String, JsonValue>, key: &str) -> Result<&'a [JsonValue], String> {
    match obj.get(key).ok_or_else(|| format!("missing field '{key}'"))? {
        JsonValue::Arr(a) => Ok(a.as_slice()),
        _ => Err(format!("field '{key}' must be an array")),
    }
}

// shortcut: parses only integer JSON numbers (no floats/exponents) and BMP \uXXXX escapes;
// upgrade only if non-POS external JSON schemas are added.
enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<JsonValue>),
    Obj(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    fn as_obj(&self) -> Result<&BTreeMap<String, JsonValue>, String> {
        match self {
            Self::Obj(m) => Ok(m),
            _ => Err("expected JSON object".to_string()),
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Result<JsonValue, String> {
        let v = self.parse_value(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err("trailing characters after JSON value".to_string());
        }
        Ok(v)
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > 32 {
            return Err("JSON nesting too deep".to_string());
        }
        self.skip_ws();
        let b = *self.bytes.get(self.pos).ok_or("unexpected end of JSON")?;
        match b {
            b'{' => self.parse_obj(depth + 1),
            b'[' => self.parse_arr(depth + 1),
            b'"' => self.parse_str().map(JsonValue::Str),
            b't' => self.expect_lit(b"true", JsonValue::Bool(true)),
            b'f' => self.expect_lit(b"false", JsonValue::Bool(false)),
            b'n' => self.expect_lit(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_int().map(JsonValue::Int),
            _ => Err(format!("unexpected byte 0x{b:02x} in JSON")),
        }
    }

    fn parse_obj(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Obj(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_str()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Obj(map));
                }
                _ => return Err("expected ',' or '}' in object".to_string()),
            }
        }
    }

    fn parse_arr(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Arr(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Arr(items));
                }
                _ => return Err("expected ',' or ']' in array".to_string()),
            }
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.expect_byte(b'"')?;
        let start = self.pos;
        let mut out = String::new();
        let mut chunk_start = start;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    let s = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                        .map_err(|e| e.to_string())?;
                    out.push_str(s);
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    let s = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                        .map_err(|e| e.to_string())?;
                    out.push_str(s);
                    self.pos += 1;
                    let esc = self.bytes.get(self.pos).copied().ok_or("unterminated escape")?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0C'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let end = self.pos + 4;
                            let hex = self
                                .bytes
                                .get(self.pos..end)
                                .ok_or("short \\u escape")?;
                            let hex_str = std::str::from_utf8(hex).map_err(|e| e.to_string())?;
                            let code = u32::from_str_radix(hex_str, 16)
                                .map_err(|_| "invalid \\u hex escape")?;
                            let ch = char::from_u32(code).ok_or("invalid unicode scalar")?;
                            out.push(ch);
                            self.pos = end;
                        }
                        _ => return Err("invalid escape sequence".to_string()),
                    }
                    chunk_start = self.pos;
                }
                0x00..=0x1F => return Err("unescaped control character in string".to_string()),
                _ => self.pos += 1,
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_int(&mut self) -> Result<i64, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err("expected digits in integer".to_string());
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err("floating-point JSON numbers are not permitted".to_string());
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        s.parse::<i64>().map_err(|e| e.to_string())
    }

    fn expect_lit(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err("invalid JSON literal".to_string())
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected '{}'", expected as char))
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
}
