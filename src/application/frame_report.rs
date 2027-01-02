//! Read-only, user-initiated import. A capture never supplies process authority.
use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use csv::StringRecord;

use crate::{
    features::frame_report::{Cadence, SpanLimit},
    metric_values::frame_report::{FrameReport, Series, Span, Stream, BUDGET_FPS},
};

const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_LINE: u64 = 64 * 1024;
const MAX_ROWS: usize = 250_001; // Includes the initial timestamp.
const MAX_STREAMS: usize = 128;

/// An import number distinguishes two reads even if the filenames and stream IDs coincide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Selection {
    pub(crate) import: u64,
    pub(crate) stream: usize,
    pub(crate) display: bool,
    pub(crate) span: usize,
}

impl Selection {
    fn sample(self, report: &FrameReport) -> Option<(&Stream, &Series, &Span)> {
        let stream = report.streams.get(self.stream)?;
        let series = if self.display {
            &stream.display
        } else {
            &stream.present
        };
        Some((stream, series, series.spans.get(self.span)?))
    }

    pub(crate) fn available(self, report: &FrameReport) -> bool {
        self.sample(report).is_some()
    }

    pub(crate) fn summary(self, report: &FrameReport, budget: usize) -> Option<serde_json::Value> {
        let (stream, series, span) = self.sample(report)?;
        let fps = BUDGET_FPS.get(budget)?;
        let over = span.over_budget[budget];
        if span.count == 0 || over > span.count {
            return None;
        }
        // Identify the selection within this session without copying capture names or paths.
        Some(serde_json::json!({
            "import": self.import,
            "stream": self.stream + 1,
            "span": self.span + 1,
            "cadence": if self.display { "display" } else { "present" },
            "frame_types": if report.labeled { "application" } else { "mixed" },
            "start_ms": span.start_ms,
            "end_ms": span.end_ms,
            "intervals": span.count,
            "elapsed_ms": span.elapsed_ms,
            "mean_fps": span.fps,
            "p50_ms": span.p50_ms,
            "p95_ms": span.p95_ms,
            "p99_ms": span.p99_ms,
            "low_1_percent_fps": span.low_1,
            "low_0_1_percent_fps": span.low_01,
            "budget_fps": fps,
            "over_budget": over,
            "over_budget_percent": 100.0 * over as f64 / span.count as f64,
            "capture_unidentified_rows": report.unidentified,
            "cadence_spans": series.spans.len(),
            "cadence_invalid_intervals": series.invalid,
            "cadence_clock_resets": series.resets,
            "stream_missing_display": report.display_tracked.then_some(stream.missing_display),
            "stream_generated": report.labeled.then_some(stream.generated),
            "stream_unknown_type": report.labeled.then_some(stream.unknown),
        }))
    }
}

pub(crate) struct Baseline {
    pub(crate) source: Selection,
    pub(crate) file: String,
    pub(crate) target: String,
    pub(crate) span: Span,
    pub(crate) labeled: bool,
    pub(crate) unidentified: usize,
    pub(crate) spans: usize,
    pub(crate) invalid: usize,
    pub(crate) resets: usize,
    pub(crate) missing_display: usize,
    pub(crate) generated: usize,
    pub(crate) unknown: usize,
    application: String,
    runtime: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Comparison {
    DifferentCadence,
    DifferentTarget,
    ValuesOnly,
    Mixed,
    Application,
}

pub(crate) fn target_label(s: &Stream) -> String {
    format!(
        "{} · PID {} · 0x{:X} {}",
        s.application, s.pid, s.chain, s.runtime
    )
}

impl Baseline {
    pub(crate) fn pin(file: &str, report: &FrameReport, source: Selection) -> Option<Self> {
        let (stream, series, span) = source.sample(report)?;
        Some(Self {
            source,
            file: file.to_owned(),
            target: target_label(stream),
            span: span.clone(),
            labeled: report.labeled,
            unidentified: report.unidentified,
            spans: series.spans.len(),
            invalid: series.invalid,
            resets: series.resets,
            missing_display: stream.missing_display,
            generated: stream.generated,
            unknown: stream.unknown,
            application: stream.application.clone(),
            runtime: stream.runtime.clone(),
        })
    }

    /// User-selected spans only. PID and swap-chain addresses are local to each capture.
    pub(crate) fn comparison(
        &self,
        report: &FrameReport,
        selected: Selection,
    ) -> Option<Comparison> {
        let (stream, _, _) = selected.sample(report)?;
        if selected == self.source {
            return None;
        }
        if selected.display != self.source.display {
            return Some(Comparison::DifferentCadence);
        }
        let known = |value: &str| {
            let value = value.trim();
            !value.is_empty()
                && !["NA", "N/A", "Unknown", "<Unknown>", "-"]
                    .iter()
                    .any(|marker| value.eq_ignore_ascii_case(marker))
        };
        let mut complete = true;
        for (base, current) in [
            (&self.application, &stream.application),
            (&self.runtime, &stream.runtime),
        ] {
            if !known(base) || !known(current) {
                complete = false;
            } else if base != current {
                return Some(Comparison::DifferentTarget);
            }
        }
        Some(if !complete || self.labeled != report.labeled {
            Comparison::ValuesOnly
        } else if self.labeled {
            Comparison::Application
        } else {
            Comparison::Mixed
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ImportError {
    Cancelled,
    Read,
    Limit,
    Header,
    Record(usize),
    Ambiguous,
    Empty,
}

impl From<SpanLimit> for ImportError {
    fn from(_: SpanLimit) -> Self {
        Self::Limit
    }
}

pub(crate) fn import(path: &Path, cancel: &AtomicBool) -> Result<FrameReport, ImportError> {
    let file = File::open(path).map_err(|_| ImportError::Read)?;
    let meta = file.metadata().map_err(|_| ImportError::Read)?;
    if !meta.is_file() {
        return Err(ImportError::Read);
    }
    if meta.len() > MAX_BYTES {
        return Err(ImportError::Limit);
    }
    parse(file, cancel)
}

struct Columns {
    app: usize,
    pid: usize,
    chain: usize,
    clock: usize,
    present: usize,
    display: Option<usize>,
    runtime: Option<usize>,
    kind: Option<usize>,
    count: usize,
}

impl Columns {
    fn new(header: &StringRecord) -> Result<Self, ImportError> {
        let unique: BTreeSet<_> = header.iter().collect();
        if unique.len() != header.len()
            || unique.contains("")
            || ["TimeInSeconds", "TimeInQPC", "TimeInDateTime"]
                .iter()
                .any(|clock| unique.contains(clock))
        {
            return Err(ImportError::Header);
        }
        let index = |name: &str| header.iter().position(|s| s == name);
        let required = |name| index(name).ok_or(ImportError::Header);
        Ok(Self {
            app: required("Application")?,
            pid: required("ProcessID")?,
            chain: required("SwapChainAddress")?,
            clock: required("TimeInMs")?,
            present: required("MsBetweenPresents")?,
            display: index("MsBetweenDisplayChange"),
            runtime: index("PresentRuntime"),
            kind: index("FrameType"),
            count: header.len(),
        })
    }
}

struct Target {
    stream: Stream,
    present: Cadence,
    display: Cadence,
}

impl Target {
    fn push(&mut self, row: &StringRecord, fields: &Columns) -> Result<(), ImportError> {
        let kind = fields.kind.map(|i| &row[i]);
        match kind {
            Some("Application") => {}
            Some("Intel XeSS-FG" | "AMD AFMF") => self.stream.generated += 1,
            _ => self.stream.unknown += 1,
        }
        // No labels means mixed cadence. An explicit non-application label
        // breaks both timelines, including the first delta that follows it.
        if kind.is_some_and(|k| k != "Application") {
            self.present.gap()?;
            self.display.gap()?;
            return Ok(());
        }
        let time = |i: usize| {
            row[i]
                .parse::<f64>()
                .ok()
                .filter(|&n| (0.0..=u64::MAX as f64).contains(&n))
        };
        let delta = |i| time(i).filter(|&n| n > 0.0 && (1000.0 / n).is_finite());
        let stamp = time(fields.clock);
        let present = delta(fields.present);
        self.present.observe(stamp, present, present, false)?;
        if let Some(index) = fields.display {
            let display = delta(index);
            self.stream.missing_display += usize::from(display.is_none());
            self.display.observe(stamp, present, display, true)?;
        }
        Ok(())
    }
}

fn parse(input: impl Read, cancel: &AtomicBool) -> Result<FrameReport, ImportError> {
    let mut reader = BufReader::new(input.take(MAX_BYTES + 1));
    let mut line = String::new();
    let mut row = StringRecord::new();
    let mut bytes = 0;
    let mut next = |line: &mut String, number| {
        if cancel.load(Ordering::Relaxed) {
            return Err(ImportError::Cancelled);
        }
        line.clear();
        // Bound each physical record before CSV parsing, even for an open quote.
        let n = Read::by_ref(&mut reader)
            .take(MAX_LINE + 1)
            .read_line(line)
            .map_err(|_| ImportError::Read)?;
        bytes += n as u64;
        if bytes > MAX_BYTES || n as u64 > MAX_LINE || (n > 0 && number > MAX_ROWS + 1) {
            return Err(ImportError::Limit);
        }
        Ok(n != 0)
    };
    if !next(&mut line, 1)? {
        return Err(ImportError::Header);
    }
    record(&line, &mut row, 1)?;
    let fields = Columns::new(&row)?;
    let mut targets = BTreeMap::<_, Target>::new();
    let mut unidentified = 0;
    let mut number = 2;
    while next(&mut line, number)? {
        record(&line, &mut row, number)?;
        let error = ImportError::Record(number);
        if row.len() != fields.count {
            return Err(error);
        }
        let app = &row[fields.app];
        let runtime = fields.runtime.map_or("", |i| &row[i]);
        let address = &row[fields.chain];
        let chain = match address
            .strip_prefix("0x")
            .or_else(|| address.strip_prefix("0X"))
        {
            Some(hex) => u64::from_str_radix(hex, 16),
            None => address.parse::<u64>(),
        };
        let (Ok(pid), Ok(chain)) = (row[fields.pid].parse::<u32>(), chain) else {
            return Err(error);
        };
        if app.len() > 1024
            || runtime.len() > 64
            || app.contains(char::is_control)
            || runtime.contains(char::is_control)
        {
            return Err(error);
        }
        number += 1;
        if pid == 0 || chain == 0 || app.trim().is_empty() {
            unidentified += 1;
            // A missing name can hide a reset within an otherwise identifiable stream.
            if let Some(target) = targets.get_mut(&(pid, chain)) {
                target.present.gap()?;
                target.display.gap()?;
            }
            continue;
        }
        let full = targets.len() == MAX_STREAMS;
        let target = match targets.entry((pid, chain)) {
            Entry::Occupied(slot) => slot.into_mut(),
            Entry::Vacant(_) if full => return Err(ImportError::Limit),
            Entry::Vacant(slot) => slot.insert(Target {
                stream: Stream {
                    application: app.to_owned(),
                    runtime: runtime.to_owned(),
                    pid,
                    chain,
                    generated: 0,
                    unknown: 0,
                    missing_display: 0,
                    present: Default::default(),
                    display: Default::default(),
                },
                present: Cadence::default(),
                display: Cadence::default(),
            }),
        };
        if target.stream.application != app || target.stream.runtime != runtime {
            return Err(ImportError::Ambiguous);
        }
        target.push(&row, &fields)?;
    }
    let mut streams = Vec::with_capacity(targets.len());
    for mut target in targets.into_values() {
        if cancel.load(Ordering::Relaxed) {
            return Err(ImportError::Cancelled);
        }
        target.stream.present = target.present.finish()?;
        target.stream.display = target.display.finish()?;
        streams.push(target.stream);
    }
    if streams.iter().all(|s| s.present.spans.is_empty()) {
        return Err(ImportError::Empty);
    }
    Ok(FrameReport {
        streams,
        unidentified,
        labeled: fields.kind.is_some(),
        display_tracked: fields.display.is_some(),
    })
}

fn record(line: &str, row: &mut StringRecord, number: usize) -> Result<(), ImportError> {
    let line = line.trim_end_matches('\n');
    let line = line.strip_suffix('\r').unwrap_or(line);
    let line = if number == 1 {
        line.trim_start_matches('\u{feff}')
    } else {
        line
    };
    if line.is_empty() || line.contains('\r') {
        return Err(ImportError::Record(number));
    }
    row.clear();
    if line.contains('"') {
        // csv accepts suffixes such as "1"0 as 10. Quotes must bound a field or form a doubled pair.
        let mut quoted = false;
        for (offset, _) in line.match_indices('"') {
            let outside = if quoted {
                line.as_bytes().get(offset + 1)
            } else {
                line.as_bytes()[..offset].last()
            };
            if !matches!(outside, None | Some(b',' | b'"')) {
                return Err(ImportError::Record(number));
            }
            quoted = !quoted;
        }
        if quoted {
            return Err(ImportError::Record(number));
        }
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .from_reader(line.as_bytes());
        reader
            .read_record(row)
            .map_err(|_| ImportError::Record(number))?;
    } else {
        for value in line.split(',') {
            row.push_field(value);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
