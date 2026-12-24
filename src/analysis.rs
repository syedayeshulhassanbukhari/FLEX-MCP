//! What a MicroProfiler capture says: frame times, the most expensive timers, groups, threads and calls, and what ran
//! inside the slowest frames. Also compares two of these summaries.

use crate::bridge::{Obj, obj};
use crate::libmp::{Event, Frame, Session};
use crate::tools::text;
use foldhash::fast::RandomState;
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, String>;
// Several lookups for each of millions of events: the default hasher takes longer than the rest of the work on them.
type HashMap<K, V> = std::collections::HashMap<K, V, RandomState>;
type HashSet<T> = std::collections::HashSet<T, RandomState>;
type IndexMap<K, V> = indexmap::IndexMap<K, V, RandomState>;

const SPIKE_TIMERS: usize = 8;
const SPIKE_THREADS: usize = 4;
const SPIKE_PATHS: usize = 2;
const SPIKE_DEPTH: usize = 16;
/// Frames read before a slow frame, so that scopes which began earlier are known.
const SPIKE_WARMUP: u32 = 2;
const TOP_FRAMES: usize = 10;
/// Longer spans are damaged data.
const MAX_SPAN_US: f64 = 1e9;

pub const FOCUS: [(&str, &[&str]); 6] = [
    ("all", &[]), ("script", &["Script", "LuaBridge"]), ("physics", &["Physics"]), ("render", &["Render"]),
    ("network", &["Network", "RbxTransport", "Replicator"]), ("jobs", &["Jobs"]),
];

/// The frames a capture was made for. A recording also holds some from before and after.
#[derive(Default)]
pub struct Window {
    pub start: Option<f64>,
    /// Studio saw no frame of the capture in time, so `start` is only a lower bound.
    pub start_estimated: bool,
    pub end: Option<f64>,
    pub requested_ms: Option<f64>,
    pub wall_ms: Option<f64>,
}

pub struct Options {
    pub focus: String,
    pub filter: Option<String>,
    pub max_timers: usize,
    pub max_groups: usize,
    pub max_timers_per_group: usize,
    pub max_related: usize,
    pub min_total_us: f64,
    pub include_idle: bool,
    pub include_gpu: bool,
    pub spike_frames: usize,
    pub start_frame: Option<f64>,
    pub end_frame: Option<f64>,
    pub window: Window,
    pub role: Option<String>,
    pub index: bool,
}

// --- numbers and rows -----------------------------------------------------------------------------

/// Whole numbers without ".0", as the plugin and the original server write them.
fn num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 { json!(n as i64) } else { json!(n) }
}
fn round(n: f64) -> f64 {
    (n + 0.5).floor()
}
fn round2(n: f64) -> f64 {
    (n * 100.0 + 0.5).floor() / 100.0
}
fn per_second(value: f64, ms: f64) -> f64 {
    if ms > 0.0 { round2(value / (ms / 1000.0)) } else { value }
}
fn percent(part: f64, whole: f64) -> f64 {
    if whole > 0.0 { round2(part / whole * 100.0) } else { 0.0 }
}
/// `sum / count`, or `otherwise` without a count.
fn average(sum: f64, count: f64, otherwise: f64) -> f64 {
    if count > 0.0 { round2(sum / count) } else { otherwise }
}
fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let index = ((sorted.len() as f64 * fraction).ceil() as usize).clamp(1, sorted.len().max(1)) - 1;
    sorted.get(index).copied().unwrap_or(0.0)
}
fn ticks(from: u64, to: u64) -> f64 {
    to.wrapping_sub(from) as i64 as f64
}

/// An object without the fields that have no value.
fn row(value: Value) -> Obj {
    let mut row = obj(value);
    row.retain(|_, v| !v.is_null());
    row
}
fn of(row: &Obj, key: &str) -> f64 {
    row.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}
fn by_most(key: &str) -> impl Fn(&Obj, &Obj) -> std::cmp::Ordering {
    move |a, b| of(b, key).total_cmp(&of(a, key))
}
fn sorted(rows: &[Obj], key: &str) -> Vec<Obj> {
    let mut rows = rows.to_vec();
    rows.sort_by(by_most(key));
    rows
}
fn only(row: &Obj, keys: &[&str]) -> Obj {
    crate::tools::pick(row, keys)
}
fn each_only(rows: &[Obj], keys: &[&str]) -> Vec<Obj> {
    rows.iter().map(|row| only(row, keys)).collect()
}
fn ranked(rows: &[Obj], limit: usize) -> Vec<Obj> {
    let rank = |(i, row): (usize, &Obj)| {
        let mut row = row.clone();
        row.insert("rank".into(), json!(i + 1));
        row
    };
    rows.iter().take(limit).enumerate().map(rank).collect()
}

fn is_idle(name: &str) -> bool {
    let name = name.to_lowercase();
    name == "idle" || name.contains("sleep")
}

#[derive(Default, Clone, Copy)]
struct Sum {
    inclusive: f64,
    exclusive: f64,
    count: f64,
    max: f64,
}
impl Sum {
    fn add(&mut self, other: Sum) {
        self.inclusive += other.inclusive;
        self.exclusive += other.exclusive;
        self.count += other.count;
        self.max = self.max.max(other.max);
    }
}

/// Microseconds in each frame.
type PerFrame = IndexMap<u32, f64>;

fn frame_impact(per_frame: Option<&PerFrame>, frames: f64) -> Obj {
    let Some(per_frame) = per_frame.filter(|p| !p.is_empty()) else {
        return obj(json!({ "active_frame_count": 0, "active_frame_pct": 0, "inclusive_us_per_frame": 0, "p95_active_frame_inclusive_us": 0, "max_frame_inclusive_us": 0 }));
    };
    let (mut most, mut most_in, mut total) = (0.0, 0, 0.0);
    let mut values: Vec<f64> = per_frame.iter().map(|(frame, us)| {
        let us = round(*us);
        total += us;
        if us > most {
            (most, most_in) = (us, *frame);
        }
        us
    }).collect();
    values.sort_by(f64::total_cmp);
    let count = values.len() as f64;
    obj(json!({
        "active_frame_count": values.len(), "active_frame_pct": num(percent(count, frames)), "inclusive_us_per_frame": num(average(total, frames, total)),
        "avg_active_frame_inclusive_us": num(round2(total / count)), "p95_active_frame_inclusive_us": num(percentile(&values, 0.95)),
        "max_frame_inclusive_us": num(most), "max_frame_id": most_in,
    }))
}

fn recommendations(groups: &[Obj], role: Option<&str>) -> Vec<Value> {
    let advice = |group: &str| match group {
        "Script" | "LuaBridge" => Some(json!({ "tool": "capture_script_profiler", "arguments": { "target": role.unwrap_or("server"), "duration_ms": 1000 }, "reason": "Script/LuaBridge timers are present." })),
        "Physics" => Some(json!({ "tool": "get_scene_analysis", "reason": "Physics timers are present; inspect scene complexity." })),
        "Render" => Some(json!({ "tool": "capture_screenshot", "reason": "Render timers are present; inspect visible scene/UI state." })),
        "Network" | "RbxTransport" | "Replicator" => Some(json!({ "tool": "get_runtime_logs", "reason": "Network/replication timers are present; correlate with gameplay events." })),
        "Jobs" => Some(json!({ "tool": "capture_micro_profiler", "arguments": { "action": "analyze", "focus": "jobs" }, "reason": "Jobs timers are present; re-analyze the saved capture narrowed to job lanes." })),
        _ => None,
    };
    groups.iter().filter_map(|row| advice(text(row, "group")?)).take(3).collect()
}

// --- frames ---------------------------------------------------------------------------------------

/// Frames with consecutive ids, and the segment to select for them if the capture has segments.
struct Range {
    segment: Option<u32>,
    first: u32,
    last: u32,
}

fn ranges(session: &mut Session) -> Result<Vec<Range>> {
    let segments = session.segments()?;
    let ranges: Vec<Range> = (0..).zip(segments).filter(|(_, (first, last))| last >= first && *first > 0).map(|(i, (first, last))| Range { segment: Some(i), first, last }).collect();
    if !ranges.is_empty() {
        return Ok(ranges);
    }
    let (first, last) = session.frame_bounds()?;
    Ok(if last == 0 { vec![] } else { vec![Range { segment: None, first: first.max(1), last }] })
}
fn select(session: &mut Session, range: &Range) -> Result<()> {
    range.segment.map_or(Ok(()), |segment| session.select_segment(segment))
}

/// A frame and the number of its range.
struct Placed {
    frame: Frame,
    range: usize,
}
impl Placed {
    fn us(&self, us_per_tick: f64) -> f64 {
        ticks(self.frame.start, self.frame.end) * us_per_tick
    }
}

/// The timer Render/Present, which each frame that Studio draws contains.
fn present_timers(session: &mut Session) -> Result<HashSet<u32>> {
    let mut present = HashSet::default();
    for id in session.timer_ids()? {
        let timer = session.timer(id)?;
        if timer.name == "Present" && timer.group.as_deref() == Some("Render") {
            present.insert(id);
        }
    }
    Ok(present)
}

/// The number of drawn ones among `frames`.
fn drawn_frames(session: &mut Session, ranges: &[Range], frames: &[&Placed], present: &HashSet<u32>) -> Result<usize> {
    let (first, last) = (frames[0], frames[frames.len() - 1]);
    let known: HashSet<u32> = frames.iter().map(|f| f.frame.id).collect();
    let mut drawn = HashSet::default();
    let groups = session.groups_like("Render")?;
    let events = session.events(false, &groups)?;
    for (i, range) in ranges.iter().enumerate().take(last.range + 1).skip(first.range) {
        let begin = if i == first.range { range.first.max(first.frame.id) } else { range.first };
        let end = if i == last.range { last.frame.id } else { range.last };
        if end < begin {
            continue;
        }
        select(session, range)?;
        session.rewind(events, begin, end)?;
        while let Some(event) = session.next(events)? {
            if event.enters && present.contains(&event.timer) && known.contains(&event.frame) {
                drawn.insert(event.frame);
            }
        }
    }
    session.close_events(events)?;
    Ok(drawn.len())
}

struct Scope {
    timer: u32,
    enter: u64,
    leave: u64,
    /// Still running at the end of the frame.
    open: bool,
    children: Vec<usize>,
    inclusive: f64,
    /// Without idle scopes and everything under them, so a waiting thread does not look like the bottleneck.
    busy: f64,
}

/// The work of one frame on the CPU. Scopes that cross its edges count only with the part inside.
fn breakdown(session: &mut Session, placed: &Placed, ranges: &[Range], offset_ms: f64, us_per_tick: f64) -> Result<Value> {
    let (frame, range) = (&placed.frame, &ranges[placed.range]);
    let mut scopes: Vec<Scope> = vec![];
    let mut roots: IndexMap<u32, Vec<usize>> = IndexMap::default();
    let mut stacks: IndexMap<u32, Vec<usize>> = IndexMap::default();
    let mut attach = |scopes: &mut Vec<Scope>, thread: u32, stack: &[usize], scope: usize| match stack.last() {
        Some(parent) => scopes[*parent].children.push(scope),
        None => roots.entry(thread).or_default().push(scope),
    };
    select(session, range)?;
    let events = session.events(false, &[])?;
    session.rewind(events, range.first.max(frame.id.saturating_sub(SPIKE_WARMUP)), frame.id)?;
    while let Some(event) = session.next(events)?.filter(|e| e.frame <= frame.id) {
        let stack = stacks.entry(event.thread).or_default();
        if event.enters {
            stack.push(scopes.len());
            scopes.push(Scope { timer: event.timer, enter: event.tick, leave: 0, open: false, children: vec![], inclusive: 0.0, busy: 0.0 });
        } else if event.leaves
            && let Some(scope) = leave(stack, |scope| scopes[*scope].timer == event.timer)
            && event.frame == frame.id
            && event.tick > frame.start
        {
            scopes[scope].leave = event.tick;
            attach(&mut scopes, event.thread, stack, scope);
        }
    }
    session.close_events(events)?;
    for (thread, stack) in &mut stacks {
        while let Some(scope) = stack.pop() {
            (scopes[scope].leave, scopes[scope].open) = (frame.end, true);
            attach(&mut scopes, *thread, stack, scope);
        }
    }

    let mut totals: IndexMap<u32, Sum> = IndexMap::default();
    let mut threads = vec![];
    for (thread, roots) in &roots {
        let mut busy = 0.0;
        for root in roots {
            measure(session, &mut scopes, *root, frame, us_per_tick, &mut totals)?;
            busy += scopes[*root].busy;
        }
        if busy > 0.0 {
            threads.push((session.thread(*thread)?.name.clone(), busy, roots));
        }
    }
    threads.sort_by(|a, b| b.1.total_cmp(&a.1));
    let length = placed.us(us_per_tick);

    let mut paths = vec![];
    for (name, _, roots) in threads.iter().take(SPIKE_PATHS) {
        let mut path = vec![];
        let mut choices: &[usize] = roots;
        // The busiest scope at each level, down to one without children.
        while path.len() < SPIKE_DEPTH
            && let Some(best) = choices.iter().copied().reduce(|best, other| if scopes[other].busy > scopes[best].busy { other } else { best })
            && scopes[best].busy > 0.0
        {
            let (scope, timer) = (&scopes[best], session.timer(scopes[best].timer)?);
            let inner: f64 = scope.children.iter().map(|c| scopes[*c].inclusive).sum();
            path.push(row(json!({
                "name": timer.name, "group": timer.group.as_deref().unwrap_or("<unknown>"), "inclusive_us": num(round(scope.inclusive)), "exclusive_us": num(round((scope.inclusive - inner).max(0.0))),
                "continues_past_frame": scope.open.then_some(true), "started_before_frame": (scope.enter < frame.start).then_some(true),
            })));
            choices = &scope.children;
        }
        paths.push(json!({ "thread": name, "path": path }));
    }
    let mut timers = vec![];
    for (id, sum) in &totals {
        let timer = session.timer(*id)?;
        if round(sum.exclusive) > 0.0 && !is_idle(&timer.name) {
            timers.push(obj(json!({ "name": timer.name, "group": timer.group.as_deref().unwrap_or("<unknown>"), "exclusive_us": num(round(sum.exclusive)), "inclusive_us": num(round(sum.inclusive)), "count": num(sum.count) })));
        }
    }
    timers.sort_by(by_most("exclusive_us"));
    timers.truncate(SPIKE_TIMERS);
    let threads: Vec<Value> = threads.iter().take(SPIKE_THREADS).map(|(name, busy, _)| json!({ "thread": name, "busy_us": num(round(*busy)), "busy_pct_of_frame": num(percent(*busy, length)) })).collect();
    Ok(json!({
        "frame_id": frame.id, "frame_absolute_id": frame.absolute, "offset_ms": num(round2(offset_ms)), "duration_us": num(round(length)),
        "threads": threads, "top_timers_by_exclusive": timers, "hot_paths": paths,
    }))
}

/// Takes the innermost entry that fits, and the ones inside it whose end is missing, off the stack.
fn leave<T>(stack: &mut Vec<T>, fits: impl Fn(&T) -> bool) -> Option<T> {
    while let Some(entry) = stack.pop() {
        if fits(&entry) {
            return Some(entry);
        }
    }
    None
}

fn measure(session: &mut Session, scopes: &mut [Scope], at: usize, frame: &Frame, us_per_tick: f64, totals: &mut IndexMap<u32, Sum>) -> Result<()> {
    let (mut inner, mut busy) = (0.0, 0.0);
    for child in scopes[at].children.clone() {
        measure(session, scopes, child, frame, us_per_tick, totals)?;
        inner += scopes[child].inclusive;
        busy += scopes[child].busy;
    }
    let scope = &mut scopes[at];
    scope.inclusive = (ticks(scope.enter.max(frame.start), scope.leave.min(frame.end)) * us_per_tick).max(0.0);
    let exclusive = (scope.inclusive - inner).max(0.0);
    scope.busy = if is_idle(&session.timer(scope.timer)?.name) { 0.0 } else { exclusive + busy };
    totals.entry(scope.timer).or_default().add(Sum { inclusive: scope.inclusive, exclusive, count: 1.0, max: 0.0 });
    Ok(())
}

// --- all events of the capture --------------------------------------------------------------------

struct Entered {
    timer: u32,
    tick: u64,
    inner_us: f64,
    frame: u32,
}

#[derive(Default)]
struct Totals {
    stacks: HashMap<u32, Vec<Entered>>,
    timers: IndexMap<u32, Sum>,
    timer_threads: HashMap<u32, IndexMap<u32, Sum>>,
    timer_frames: HashMap<u32, PerFrame>,
    /// By the timers of the outer and the inner scope.
    calls: IndexMap<(u32, u32), Sum>,
    frames: HashSet<u32>,
    events: u64,
    enters: u64,
    leaves: u64,
    unmatched: u64,
    dropped: u64,
}

impl Totals {
    /// `counted` says whether a frame belongs to the analyzed ones.
    fn add(&mut self, event: Event, us_per_tick: f64, counted: &HashSet<u32>) {
        let stack = self.stacks.entry(event.thread).or_default();
        let counts = counted.contains(&event.frame);
        if counts {
            self.events += 1;
            self.enters += u64::from(event.enters);
            self.leaves += u64::from(!event.enters && event.leaves);
            self.frames.insert(event.frame);
        }
        if event.enters {
            stack.push(Entered { timer: event.timer, tick: event.tick, inner_us: 0.0, frame: event.frame });
            return;
        }
        if !event.leaves {
            return;
        }
        let Some(entered) = leave(stack, |entered| entered.timer == event.timer) else {
            self.unmatched += u64::from(counts);
            return;
        };
        let us = ticks(entered.tick, event.tick) * us_per_tick;
        if !(0.0..=MAX_SPAN_US).contains(&us) {
            self.dropped += u64::from(counts);
            return;
        }
        let outer = stack.last_mut().map(|outer| {
            outer.inner_us += us;
            outer.timer
        });
        if !counts {
            return;
        }
        let sum = Sum { inclusive: us, exclusive: (us - entered.inner_us).max(0.0), count: 1.0, max: us };
        if let Some(outer) = outer {
            self.calls.entry((outer, event.timer)).or_default().add(sum);
        }
        self.timers.entry(event.timer).or_default().add(sum);
        self.timer_threads.entry(event.timer).or_default().entry(event.thread).or_default().add(sum);
        let frame = if counted.contains(&entered.frame) { entered.frame } else { event.frame };
        *self.timer_frames.entry(event.timer).or_default().entry(frame).or_default() += us;
    }
}

/// Rows of an analysis share these fields.
struct Scale {
    ms: f64,
    frames: f64,
}
impl Scale {
    fn cost(&self, sum: Sum) -> (f64, f64, f64, f64) {
        (round(sum.inclusive), round(sum.exclusive), round(sum.max), average(round(sum.inclusive), sum.count, 0.0))
    }
    fn wall_share(&self, us: f64) -> Value {
        num(percent(us, self.ms * 1000.0))
    }
    fn rate(&self, value: f64) -> Value {
        num(per_second(value, self.ms))
    }
    fn each_frame(&self, count: f64) -> Value {
        num(average(count, self.frames, count))
    }
}
/// How far the longest call is from the average one.
fn spread(max: f64, average: f64) -> Option<Value> {
    (average > 0.0).then(|| num(round2(max / average)))
}

pub fn analyze(capture: Vec<u8>, options: &Options) -> Result<Obj> {
    let bytes = capture.len();
    let refused = |message: &str| Ok(obj(json!({ "error": "micro_profiler_decode_failed", "message": message, "bytes": bytes })));
    let Some(mut session) = Session::open(capture)? else {
        return refused("LibMP could not open the capture. It is not a MicroProfiler capture, or it is damaged or truncated.");
    };
    if !session.is_valid()? {
        return refused("LibMP reports the capture invalid. It is not a MicroProfiler capture, or it is damaged or truncated.");
    }
    let mut result = summarize(&mut session, options)?;
    let (library, format) = session.versions()?;
    result.insert("libmp".into(), json!({ "library_version": library, "data_format_version": format }));
    Ok(result)
}

fn summarize(session: &mut Session, options: &Options) -> Result<Obj> {
    let window = &options.window;
    let clock = session.clock()?;
    let valid = |ms: f64| ms > 0.0 && ms.is_finite();
    let (cpu, gpu) = clock.unwrap_or_default();
    if !valid(cpu) || (options.include_gpu && !valid(gpu)) {
        return Ok(row(json!({
            "error": "micro_profiler_clock_unavailable", "message": "The MicroProfiler capture did not report a valid tick length, so its times cannot be converted.",
            "tick_to_ms_cpu": clock.map(|c| num(c.0)), "tick_to_ms_gpu": clock.map(|c| num(c.1)),
        })));
    }
    let us_per_tick = cpu * 1000.0;
    let us_per_gpu_tick = if valid(gpu) { gpu * 1000.0 } else { us_per_tick };

    // The frames to analyze.
    let ranges = ranges(session)?;
    let mut all = vec![];
    for (i, range) in ranges.iter().enumerate() {
        select(session, range)?;
        for id in range.first..=range.last {
            all.extend(session.frame(id)?.map(|frame| Placed { frame, range: i }));
        }
    }
    let (mut before, mut after, mut outside, mut paused) = (0, 0, 0, 0);
    let mut chosen: Vec<&Placed> = vec![];
    for placed in &all {
        let (id, absolute) = (f64::from(placed.frame.id), f64::from(placed.frame.absolute));
        if window.start.is_some_and(|start| absolute < start) {
            before += 1;
        } else if window.end.is_some_and(|end| absolute > end) {
            after += 1;
        } else if options.start_frame.is_some_and(|start| id < start) || options.end_frame.is_some_and(|end| id > end) {
            outside += 1;
        } else if placed.frame.paused {
            paused += 1; // one frame spans the whole pause and holds no work
        } else {
            chosen.push(placed);
        }
    }
    let (capture_min, capture_max) = (all.first().map_or(0, |f| f.frame.id), all.last().map_or(0, |f| f.frame.id));
    let (Some(first), Some(last)) = (chosen.first().copied(), chosen.last().copied()) else {
        let message = if window.start.is_some() && outside == 0 {
            "Studio rendered no frames during the capture, so MicroProfiler recorded no data. Studio draws frames only while its window can be displayed, which stops when the display turns off (for example after the power-saving timeout) or Studio is minimized. Wake the display or restore Studio, then retry.".to_string()
        } else {
            format!("The capture has no frames in the selected range (it holds frames {capture_min}-{capture_max}).")
        };
        return Ok(obj(json!({
            "error": "micro_profiler_no_frames", "message": message, "capture_frame_min": capture_min, "capture_frame_max": capture_max,
            "frames_before_capture": before, "frames_after_capture": after, "frames_outside_range": outside, "paused_frames": paused,
        })));
    };
    let counted: HashSet<u32> = chosen.iter().map(|f| f.frame.id).collect();

    // One pass over their events. It begins a frame early, so that scopes open at the first frame are known.
    let mut focus = vec![];
    for mask in FOCUS.iter().find(|(name, _)| *name == options.focus).map_or(&[][..], |(_, masks)| masks) {
        for id in session.groups_like(mask)? {
            if !focus.contains(&id) {
                focus.push(id);
            }
        }
    }
    let present = present_timers(session)?;
    let mut drawn = HashSet::default();
    let mut totals = Totals::default();
    let events = session.events(options.include_gpu, &focus)?;
    let mut previous_end = None;
    for (i, range) in ranges.iter().enumerate().take(last.range + 1).skip(first.range) {
        let begin = if i == first.range { range.first.max(first.frame.id - 1) } else { range.first };
        let end = if i == last.range { last.frame.id } else { range.last };
        if end < begin {
            continue;
        }
        if previous_end.replace(end).is_some_and(|previous: u32| begin != previous + 1) {
            totals.stacks.clear(); // frames are missing in between
        }
        select(session, range)?;
        session.rewind(events, begin, end)?;
        while let Some(event) = session.next(events)? {
            if event.enters && !event.is_gpu && present.contains(&event.timer) && counted.contains(&event.frame) {
                drawn.insert(event.frame);
            }
            totals.add(event, if event.is_gpu { us_per_gpu_tick } else { us_per_tick }, &counted);
        }
    }
    session.close_events(events)?;

    // The first frames of a capture can be without events, so the analysis runs from the first to the last with some.
    let has_events = |f: &&Placed| totals.frames.contains(&f.frame.id);
    let analyzed = match (chosen.iter().position(has_events), chosen.iter().rposition(has_events)) {
        (Some(from), Some(to)) => &chosen[from..=to],
        _ => &chosen[..],
    };
    let (first_analyzed, last_analyzed) = (&analyzed[0].frame, &analyzed[analyzed.len() - 1].frame);
    let offset_ms = |f: &Placed| ticks(first_analyzed.start, f.frame.start) * us_per_tick / 1000.0;
    let mut timed: Vec<(&Placed, f64)> = analyzed.iter().map(|f| (*f, f.us(us_per_tick))).filter(|(_, us)| *us > 0.0 && *us <= MAX_SPAN_US).map(|(f, us)| (f, round(us))).collect();
    timed.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut durations: Vec<f64> = timed.iter().map(|(_, us)| *us).collect();
    durations.sort_by(f64::total_cmp);
    let (total_us, count) = (durations.iter().sum::<f64>(), durations.len());
    let over = |limit: f64| durations.iter().filter(|us| **us > limit).count();
    let top: Vec<Obj> = timed.iter().take(TOP_FRAMES).map(|(f, us)| row(json!({
        "frame_id": f.frame.id, "frame_absolute_id": f.frame.absolute, "offset_ms": num(round2(offset_ms(f))), "duration_us": num(*us), "incomplete": f.frame.incomplete.then_some(true),
    }))).collect();
    let mut frame_summary = obj(json!({
        "frames": count, "total_duration_us": num(total_us), "avg_us": num(average(total_us, count as f64, 0.0)),
        "p50_us": num(percentile(&durations, 0.5)), "p95_us": num(percentile(&durations, 0.95)), "p99_us": num(percentile(&durations, 0.99)), "max_us": num(durations.last().copied().unwrap_or(0.0)),
        "frames_over_16_7ms": over(16_700.0), "frames_over_33_3ms": over(33_300.0),
        "incomplete_frames": analyzed.iter().filter(|f| f.frame.incomplete).count(), "paused_frames": paused, "top_frames": top,
    }));
    let analysis_us = if total_us > 0.0 { total_us } else { window.requested_ms.unwrap_or(0.0) * 1000.0 };
    let scale = Scale { ms: analysis_us / 1000.0, frames: if count > 0 { count } else { analyzed.len() } as f64 };
    let seconds = scale.ms / 1000.0;
    let fps = |frames: usize| if seconds > 0.0 { round2(frames as f64 / seconds) } else { 0.0 };
    frame_summary.insert("frames_per_second".into(), num(fps(count)));
    // Studio's rate of drawing. A MicroProfiler frame follows the task scheduler, which keeps its rate while Studio draws
    // less often. A focus on other groups has left the timer out above, and nothing was read there if the frame before the
    // first one is damaged.
    let drawn = match (present.is_empty(), options.focus.as_str()) {
        (true, _) => None,
        (_, "all" | "render") if totals.events > 0 => Some(drawn.len()),
        _ => Some(drawn_frames(session, &ranges, analyzed, &present)?),
    };
    if let Some(drawn) = drawn {
        frame_summary.insert("presented_frames".into(), json!(drawn));
        frame_summary.insert("presented_fps".into(), num(fps(drawn)));
    }

    // Rows for timers, with the sums of their groups and threads.
    let filter = options.filter.as_ref().map(|f| f.to_lowercase());
    let (mut idle, mut small, mut filtered) = (0, 0, 0);
    let mut timers: IndexMap<u32, Obj> = IndexMap::default();
    let mut groups: IndexMap<String, (Sum, Vec<Obj>, PerFrame)> = IndexMap::default();
    let mut threads: IndexMap<u32, (Sum, Vec<Obj>)> = IndexMap::default();
    for (id, sum) in &totals.timers {
        let timer = session.timer(*id)?;
        let (us, exclusive, max, avg) = scale.cost(*sum);
        if !options.include_idle && is_idle(&timer.name) {
            idle += 1;
            continue;
        }
        if us < options.min_total_us {
            small += 1;
            continue;
        }
        if filter.as_ref().is_some_and(|filter| !format!("{} {}", timer.name, timer.group.as_deref().unwrap_or("")).to_lowercase().contains(filter)) {
            filtered += 1;
            continue;
        }
        let group = timer.group.as_deref().unwrap_or("<unknown>");
        let mut line = row(json!({
            "timer_id": id, "name": timer.name, "group": group, "inclusive_us": num(us), "inclusive_us_per_s": scale.rate(us), "exclusive_us": num(exclusive), "exclusive_pct": num(percent(exclusive, us)),
            "count": num(sum.count), "count_per_s": scale.rate(sum.count), "count_per_frame": scale.each_frame(sum.count), "avg_invocation_us": num(avg), "max_invocation_us": num(max),
            "pct_of_analyzed_wall": scale.wall_share(us), "max_to_avg": spread(max, avg),
        }));
        let per_frame = totals.timer_frames.get(id);
        line.extend(frame_impact(per_frame, scale.frames));
        if timer.is_user {
            line.insert("is_user_timer".into(), json!(true));
        }
        let (group_sum, group_rows, group_frames) = groups.entry(group.into()).or_default();
        group_sum.add(*sum);
        group_rows.push(line.clone()); // for rows of the group, which show only fields that are complete here
        for (frame, us) in per_frame.into_iter().flatten() {
            *group_frames.entry(*frame).or_default() += us;
        }
        let mut on_threads = vec![];
        for (thread, sum) in totals.timer_threads.get(id).into_iter().flatten() {
            let (us, exclusive, max, _) = scale.cost(*sum);
            let known = session.thread(*thread)?;
            let (thread_sum, thread_rows) = threads.entry(*thread).or_default();
            thread_sum.add(*sum);
            thread_rows.push(obj(json!({ "timer_id": id, "name": timer.name, "group": group, "inclusive_us": num(us), "exclusive_us": num(exclusive), "count": num(sum.count), "max_invocation_us": num(max) })));
            on_threads.push(row(json!({ "thread_id": thread, "thread_name": known.name, "is_gpu": known.is_gpu.then_some(true), "inclusive_us": num(us), "exclusive_us": num(exclusive), "count": num(sum.count) })));
        }
        on_threads.sort_by(by_most("inclusive_us"));
        on_threads.truncate(options.max_related);
        if !on_threads.is_empty() {
            line.insert("top_threads".into(), json!(on_threads));
        }
        timers.insert(*id, line);
    }

    // Calls from one timer into another.
    let mut calls = vec![];
    let (mut parents, mut children): (HashMap<u32, Vec<Obj>>, HashMap<u32, Vec<Obj>>) = Default::default();
    for ((outer, inner), sum) in &totals.calls {
        let (Some(parent), Some(child)) = (timers.get(outer), timers.get(inner)) else { continue };
        let (us, _, max, avg) = scale.cost(*sum);
        let named = |row: &Obj| only(row, &["timer_id", "name", "group"]);
        let related = |row: &Obj, whole: &Obj| {
            let mut out = named(row);
            out.extend(obj(json!({ "inclusive_us": num(us), "count": num(sum.count), "pct_of_timer_inclusive": num(percent(us, of(whole, "inclusive_us"))) })));
            out
        };
        calls.push(row(json!({
            "parent": named(parent), "child": named(child), "inclusive_us": num(us), "inclusive_us_per_s": scale.rate(us), "count": num(sum.count), "count_per_s": scale.rate(sum.count),
            "avg_invocation_us": num(avg), "max_invocation_us": num(max), "max_to_avg": spread(max, avg),
        })));
        parents.entry(*inner).or_default().push(related(parent, child));
        children.entry(*outer).or_default().push(related(child, parent));
    }
    calls.sort_by(by_most("inclusive_us"));
    let mut timer_rows = vec![];
    for (id, mut line) in timers {
        for (key, related) in [("top_parents", parents.get(&id)), ("top_children", children.get(&id))] {
            let mut related = related.map_or_else(Vec::new, |rows| sorted(rows, "inclusive_us"));
            related.truncate(options.max_related);
            if !related.is_empty() {
                line.insert(key.into(), json!(related));
            }
        }
        timer_rows.push(line);
    }
    timer_rows.sort_by(by_most("inclusive_us"));

    let with_timers = |line: &mut Obj, rows: &[Obj], keys: &[&str]| {
        if options.max_timers_per_group > 0 && !rows.is_empty() {
            let mut rows = sorted(rows, "inclusive_us");
            rows.truncate(options.max_timers_per_group);
            line.insert("top_timers".into(), json!(each_only(&rows, keys)));
        }
    };
    let mut thread_rows = vec![];
    for (id, (sum, rows)) in &threads {
        let known = session.thread(*id)?;
        let (us, exclusive, max, _) = scale.cost(*sum);
        let mut line = row(json!({
            "thread_id": id, "thread_name": known.name, "is_gpu": known.is_gpu.then_some(true), "inclusive_us": num(us), "inclusive_us_per_s": scale.rate(us), "exclusive_us": num(exclusive),
            "exclusive_pct": num(percent(exclusive, us)), "count": num(sum.count), "count_per_s": scale.rate(sum.count), "max_invocation_us": num(max), "pct_of_analyzed_wall": scale.wall_share(us),
        }));
        with_timers(&mut line, rows, &["timer_id", "name", "group", "inclusive_us", "exclusive_us", "count", "max_invocation_us"]);
        thread_rows.push(line);
    }
    thread_rows.sort_by(by_most("inclusive_us"));
    let mut group_rows = vec![];
    for (name, (sum, rows, per_frame)) in &groups {
        let (us, exclusive, ..) = scale.cost(*sum);
        let mut line = obj(json!({
            "group": name, "inclusive_us": num(us), "inclusive_us_per_s": scale.rate(us), "exclusive_us": num(exclusive), "exclusive_pct": num(percent(exclusive, us)), "count": num(sum.count),
            "count_per_s": scale.rate(sum.count), "count_per_frame": scale.each_frame(sum.count), "timer_count": rows.len(), "pct_of_analyzed_wall": scale.wall_share(us),
        }));
        line.extend(frame_impact(Some(per_frame), scale.frames));
        with_timers(&mut line, rows, &["timer_id", "name", "inclusive_us", "inclusive_us_per_s", "exclusive_us", "count", "max_invocation_us", "max_frame_inclusive_us"]);
        group_rows.push(line);
    }
    group_rows.sort_by(by_most("inclusive_us"));

    let mut spikes = vec![];
    for (placed, _) in timed.iter().take(options.spike_frames) {
        spikes.push(breakdown(session, placed, &ranges, offset_ms(placed), us_per_tick)?);
    }

    // How far the result can be trusted.
    let (mut reasons, mut notes): (Vec<&str>, Vec<String>) = Default::default();
    if options.focus != "all" {
        notes.push("focus filters events before stack aggregation; exclusive_us is exclusive within emitted focused events, not the full capture.".into());
    }
    let limited = options.start_frame.is_some() || options.end_frame.is_some();
    let dropped = window.start.filter(|_| !window.start_estimated && !limited).map_or(0.0, |start| (f64::from(first.frame.absolute) - start).max(0.0));
    let missing = window.end.filter(|_| !limited).map_or(0.0, |end| (end - f64::from(last.frame.absolute)).max(0.0));
    if missing > 1.0 {
        reasons.push("capture_end_missing");
        notes.push(format!("The recording ends {missing} frames before the capture was stopped, so its last {missing} frames are not analyzed."));
    }
    if dropped > 0.0 {
        reasons.push("capture_history_truncated");
        notes.push(format!("Studio's MicroProfiler history dropped the first {dropped} frames of this capture before it was read, so the analysis covers {} ms of the capture.", round(scale.ms)));
    }
    let average_ms = if count > 0 { total_us / count as f64 / 1000.0 } else { 0.0 };
    if let Some(wall) = window.wall_ms.filter(|wall| !limited && dropped == 0.0 && missing <= 1.0 && wall - scale.ms > (wall * 0.1).max(2.0 * average_ms)) {
        reasons.push("capture_coverage_below_requested");
        notes.push(format!("The analyzed frames cover {} ms of the {} ms capture. Times and rates are correct for that span.", round(scale.ms), round(wall)));
    }
    // Without focus Studio draws about 15 frames per second. All of it may slow down to that rate, or only the drawing.
    let median = percentile(&durations, 0.5);
    let mut throttled = false;
    if count >= 5 && (63_000.0..=70_000.0).contains(&median) {
        throttled = true;
        notes.push(format!("The median frame took {} ms, about 15 frames per second: the rate Studio draws at when its window is not focused. If the game should run faster, bring Studio to the front and capture again.", round2(median / 1000.0)));
    } else if let Some(drawn) = drawn.filter(|drawn| *drawn > 0 && count >= 10 && (*drawn as f64) < count as f64 * 0.75) {
        throttled = true;
        notes.push(format!("Studio drew {} frames per second while this Studio process ran {}: it draws less often than it simulates, as it does while its window is in the background (about 15 fps). Rendering and per-frame costs reflect that reduced rate, not the game at full speed; bring Studio to the front and capture again.", fps(drawn), fps(count)));
    }

    let open: usize = totals.stacks.values().map(Vec::len).sum();
    let top_groups = ranked(&group_rows, options.max_groups);
    let analysis_window = row(json!({
        "analysis_duration_us": num(analysis_us), "analyzed_frame_min": first_analyzed.id, "analyzed_frame_max": last_analyzed.id, "analyzed_frame_count": num(scale.frames),
        "analyzed_absolute_frame_min": first_analyzed.absolute, "analyzed_absolute_frame_max": last_analyzed.absolute, "capture_frame_min": capture_min, "capture_frame_max": capture_max,
        "segments": ranges.len(), "frames_before_capture": before, "frames_after_capture": after, "frames_outside_range": outside, "frames_without_events_trimmed": chosen.len() - analyzed.len(),
        "frames_dropped": num(dropped), "frames_missing_at_end": num(missing), "requested_duration_ms": window.requested_ms.map(num),
        "capture_wall_ms": window.wall_ms.map(|ms| num(round2(ms))), "coverage_pct": window.wall_ms.map(|ms| num(percent(scale.ms, ms))),
        "start_frame": options.start_frame.map(num), "end_frame": options.end_frame.map(num),
    }));
    let mut result = obj(json!({
        "schema_version": 3, "ok": true, "scope": "micro_profiler", "time_unit": "microseconds",
        "time_basis": "MicroProfiler ticks converted with the capture's clock (GlobalDesc TickToMsCpu; TickToMsGpu for the GPU thread). inclusive_us is cumulative nested timer time and can overlap across nested timers/threads; do not sum rows as total frame time.",
        "clock": { "tick_to_ms_cpu": num(cpu), "tick_to_ms_gpu": num(gpu) },
        "analysis_window": analysis_window,
        "applied": row(json!({
            "focus": options.focus, "filter": options.filter, "include_idle": options.include_idle, "include_gpu": options.include_gpu, "min_total_us": num(options.min_total_us), "max_groups": options.max_groups,
            "max_timers": options.max_timers, "max_timers_per_group": options.max_timers_per_group, "max_related_timers": options.max_related, "spike_frames": options.spike_frames, "sort": "inclusive_us_desc",
        })),
        "counts": {
            "timers": session.timer_ids()?.len(), "threads": session.thread_ids()?.len(), "events": totals.events, "enter_events": totals.enters, "exit_events": totals.leaves,
            "unmatched_exits": totals.unmatched, "dropped_spans": totals.dropped, "open_stack_entries_at_end": open,
        },
        "frame_summary": frame_summary,
        "spike_frames": spikes,
        "top_groups": top_groups,
        "top_groups_by_exclusive": each_only(&ranked(&sorted(&group_rows, "exclusive_us"), options.max_groups), &["rank", "group", "exclusive_us", "exclusive_pct", "inclusive_us", "count", "timer_count"]),
        "top_threads": ranked(&thread_rows, options.max_groups),
        "top_call_edges": ranked(&calls, options.max_timers),
        "top_timers": ranked(&timer_rows, options.max_timers),
        "top_timers_by_exclusive": each_only(&ranked(&sorted(&timer_rows, "exclusive_us"), options.max_timers), &[
            "rank", "timer_id", "name", "group", "exclusive_us", "exclusive_pct", "inclusive_us", "count", "avg_invocation_us", "max_invocation_us", "max_frame_inclusive_us", "max_frame_id",
        ]),
        "data_quality": row(json!({
            "unmatched_exits": totals.unmatched, "dropped_spans": totals.dropped, "open_stack_entries_at_end": open, "render_throttled": throttled,
            "partial": !reasons.is_empty(), "partial_reasons": reasons, "notes": (!notes.is_empty()).then_some(notes),
        })),
        "recommended_tools": recommendations(&top_groups, options.role.as_deref()),
    }));
    let omitted: Obj = [("idle", idle), ("below_min_total_us", small), ("filtered_out", filtered)].into_iter().filter(|(_, n)| *n > 0).map(|(key, n)| (key.to_string(), json!(n))).collect();
    if !omitted.is_empty() {
        result.insert("omitted".into(), omitted.into());
    }
    if options.index {
        result.insert("comparison_index".into(), json!({
            "timers": each_only(&timer_rows, &["timer_id", "name", "group", "inclusive_us", "inclusive_us_per_s", "exclusive_us", "count", "count_per_s", "active_frame_count", "inclusive_us_per_frame", "max_frame_inclusive_us", "max_frame_id"]),
            "groups": each_only(&group_rows, &["group", "inclusive_us", "inclusive_us_per_s", "exclusive_us", "count", "timer_count", "active_frame_count", "inclusive_us_per_frame", "max_frame_inclusive_us", "max_frame_id"]),
            "threads": each_only(&thread_rows, &["thread_id", "thread_name", "is_gpu", "inclusive_us", "inclusive_us_per_s", "exclusive_us", "count"]),
            "call_edges": each_only(&calls, &["parent", "child", "inclusive_us", "inclusive_us_per_s", "count", "max_invocation_us"]),
        }));
    }
    Ok(result)
}

// --- comparison -----------------------------------------------------------------------------------

fn field<'a>(row: &'a Obj, key: &str) -> &'a str {
    text(row, key).unwrap_or("")
}
fn or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}
fn objects(value: Option<&Value>) -> Vec<&Obj> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object).collect()
}
/// The rows of the full index, or else the ones that a summary shows.
fn rows_of<'a>(body: &'a Obj, key: &str, shown: &str) -> Vec<&'a Obj> {
    let indexed = objects(body.get("comparison_index").and_then(|index| index.get(key)));
    if indexed.is_empty() { objects(body.get(shown)) } else { indexed }
}
fn duration_ms(body: &Obj) -> f64 {
    let positive = |value: Option<&Value>| value.and_then(Value::as_f64).filter(|n| *n > 0.0);
    positive(body.get("analysis_window").and_then(|w| w.get("analysis_duration_us"))).map(|us| us / 1000.0).or_else(|| positive(body.get("duration_ms"))).unwrap_or(1000.0)
}

/// One row for each name that `key` gives, with the difference of both sides.
fn differences(current: &[&Obj], baseline: &[&Obj], (current_ms, baseline_ms): (f64, f64), old: Option<&str>, limit: usize, key: impl Fn(&Obj) -> String, label: impl Fn(&Obj, &str) -> Obj) -> Vec<Obj> {
    let mut found: IndexMap<String, [Option<&Obj>; 2]> = IndexMap::default();
    for (side, rows) in [current, baseline].into_iter().enumerate() {
        for row in rows {
            let key = key(row);
            if !key.is_empty() {
                found.entry(key).or_default()[side] = Some(*row);
            }
        }
    }
    let rate = |value: f64, ms: f64| if ms > 0.0 { value / (ms / 1000.0) } else { value };
    let mut rows: Vec<Obj> = found.iter().map(|(key, sides)| {
        let value = |side: usize, field: &str| sides[side].map_or(0.0, |row| of(row, field));
        let inclusive = |side: usize| Some(value(side, "inclusive_us")).filter(|us| *us != 0.0).unwrap_or_else(|| value(side, "total_us"));
        let (us, exclusive, count) = ([inclusive(0), inclusive(1)], [value(0, "exclusive_us"), value(1, "exclusive_us")], [value(0, "count"), value(1, "count")]);
        let mut line = sides[0].or(sides[1]).map(|row| label(row, key)).unwrap_or_default();
        line.extend(obj(json!({ "matched_by": "stable_label", "match_confidence": "medium" })));
        let mut put = |name: &str, [now, then]: [f64; 2], rounded: bool| {
            for (side, value) in [("current", now), ("baseline", then), ("delta", now - then)] {
                line.insert(format!("{side}_{name}"), num(if rounded { round2(value) } else { value }));
            }
        };
        let rates = |[now, then]: [f64; 2]| [rate(now, current_ms), rate(then, baseline_ms)];
        put("inclusive_us", us, false);
        put("inclusive_us_per_s", rates(us), true);
        put("exclusive_us", exclusive, false);
        put("exclusive_us_per_s", rates(exclusive), true);
        put("count", count, false);
        put("count_per_s", rates(count), true);
        if current.is_empty() || baseline.is_empty() {
            line.insert("match_scope".into(), json!("returned_rows"));
        }
        if let Some(old) = old {
            line.retain(|key, _| !["inclusive_us", "exclusive_us", "count_per_s"].iter().any(|name| *key == format!("{old}_{name}") || *key == format!("delta_{name}")));
        }
        let [now, then] = rates(us);
        if then != 0.0 || now == 0.0 {
            line.insert("delta_pct".into(), num(if then == 0.0 { 0.0 } else { round2((now - then) / then * 100.0) }));
        }
        line
    }).collect();
    rows.sort_by(|a, b| of(b, "delta_inclusive_us_per_s").abs().total_cmp(&of(a, "delta_inclusive_us_per_s").abs()));
    rows.truncate(limit);
    rows
}

pub fn compare(current: &Obj, baseline: &Obj, labels: (Option<&str>, Option<&str>), limit: usize) -> Value {
    let times = (duration_ms(current), duration_ms(baseline));
    // Before schema 2, ticks were taken for nanoseconds. Failed captures have no schema.
    let is_old = |body: &Obj| if text(body, "error").is_some() { None } else { Some(of(body, "schema_version") < 2.0) };
    let old = match (is_old(current), is_old(baseline)) {
        (Some(false), Some(true)) => Some("baseline"),
        (Some(true), Some(false)) => Some("current"),
        _ => None,
    };
    let rows = |key: &str, shown: &str| (rows_of(current, key, shown), rows_of(baseline, key, shown));
    let (groups, timers, threads, calls) = (rows("groups", "top_groups"), rows("timers", "top_timers"), rows("threads", "top_threads"), rows("call_edges", "top_call_edges"));
    let empty = Obj::new();
    let end = |line: &Obj, key: &str| {
        let end = line.get(key).and_then(Value::as_object).unwrap_or(&empty);
        format!("{}::{}", field(end, "group"), or(field(end, "name"), field(end, "timer_id")))
    };
    let coverage = |body: &Obj| if body.get("comparison_index").is_some_and(Value::is_object) { "comparison_index" } else { "returned_rows" };
    let mut result = json!({
        "baseline_label": labels.0.unwrap_or("baseline"), "current_label": labels.1.unwrap_or("current"),
        "basis": "inclusive_us_per_second normalized by each capture analysis duration; deltas use current minus baseline.",
        "coverage": { "current": coverage(current), "baseline": coverage(baseline) },
        "duration_ms": { "baseline": num(times.1), "current": num(times.0) },
        "groups": differences(&groups.0, &groups.1, times, old, limit, |line| field(line, "group").into(), |line, key| obj(json!({ "group": or(field(line, "group"), key) }))),
        "timers": differences(&timers.0, &timers.1, times, old, limit,
            |line| format!("{}::{}", field(line, "group"), or(field(line, "name"), field(line, "timer_id"))),
            |line, key| {
                let mut parts = key.split("::");
                let (group, name) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                row(json!({ "group": or(field(line, "group"), group), "name": or(field(line, "name"), name), "timer_id": line.get("timer_id") }))
            }),
        "threads": differences(&threads.0, &threads.1, times, old, limit,
            |line| or(field(line, "thread_name"), &num(of(line, "thread_id")).to_string()).into(),
            |line, key| row(json!({ "thread_id": line.get("thread_id"), "thread_name": or(field(line, "thread_name"), key), "is_gpu": line.get("is_gpu") }))),
        "call_edges": differences(&calls.0, &calls.1, times, old, limit,
            |line| format!("{}::>::{}", end(line, "parent"), end(line, "child")),
            |line, key| {
                let side = |name: &str| line.get(name).filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({ "label": key }));
                obj(json!({ "parent": side("parent"), "child": side("child") }))
            }),
    });
    if let Some(old) = old {
        result["warnings"] = json!([format!("The {old} summary predates schema_version 2 and assumed nanosecond MicroProfiler ticks, so its CPU absolute times and count_per_s are scaled by the CPU timer rate. Absolute and count-rate deltas are omitted; *_us_per_s deltas and delta_pct remain comparable for CPU work, but not for GPU-thread rows (include_gpu). Recapture it for full comparisons.")]);
    }
    result
}
