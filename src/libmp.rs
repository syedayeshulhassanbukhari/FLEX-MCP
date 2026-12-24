//! Reads MicroProfiler captures with Roblox's own LibMP (https://github.com/Roblox/libmp, version 1.1, MIT License;
//! it contains FlatBuffers, Apache License 2.0, and LZ4, BSD 2-Clause License). assets/libmp.wasm is the module
//! that the JavaScript edition of LibMP carries, and runs here in an interpreter.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;
use wasmi::{Caller, Engine, Error, ExternType, Instance, Linker, Memory, Module, Store, TypedFunc, Val};

type Result<T> = std::result::Result<T, String>;

fn failed(error: Error) -> String {
    format!("LibMP could not read the capture: {error}")
}

struct Host {
    capture: Vec<u8>,
}

pub struct Session {
    store: Store<Host>,
    instance: Instance,
    memory: Memory,
    step: TypedFunc<i32, i32>,
    /// The session, as an address in the module's memory. So are all other addresses here.
    at: i32,
    timers: HashMap<u32, Rc<Timer>>,
    threads: HashMap<u32, Rc<Thread>>,
}

pub struct Timer {
    pub name: String,
    pub group: Option<String>,
    pub is_user: bool,
}
pub struct Thread {
    pub name: String,
    pub is_gpu: bool,
}
pub struct Frame {
    pub id: u32,
    pub absolute: u32,
    pub start: u64,
    pub end: u64,
    pub paused: bool,
    pub incomplete: bool,
}
/// Where a scope begins or ends.
#[derive(Clone, Copy)]
pub struct Event {
    pub frame: u32,
    pub thread: u32,
    pub timer: u32,
    pub tick: u64,
    pub is_gpu: bool,
    pub enters: bool,
    pub leaves: bool,
}

/// Reads scope events. `Session::close_events` ends it.
#[derive(Clone, Copy)]
pub struct Events {
    at: i32,
    state: i32,
}

fn module() -> &'static Module {
    static MODULE: OnceLock<Module> = OnceLock::new();
    MODULE.get_or_init(|| Module::new(&Engine::default(), include_bytes!("../assets/libmp.wasm")).expect("LibMP's module is valid"))
}

fn memory_of(caller: &Caller<'_, Host>) -> std::result::Result<Memory, Error> {
    caller.get_export("memory").and_then(|e| e.into_memory()).ok_or_else(|| Error::new("LibMP has no memory"))
}

/// What the module asks of its host: bytes of the capture, and to print messages. Everything else answers 0.
fn imports() -> std::result::Result<Linker<Host>, Error> {
    let module = module();
    let mut linker = Linker::new(module.engine());
    linker.allow_shadowing(true);
    for import in module.imports() {
        if let ExternType::Func(kind) = import.ty() {
            linker.func_new(import.module(), import.name(), kind.clone(), |_, _, _| Ok(()))?; // results start as 0
        }
    }
    linker.func_wrap("env", "GprxExtDataOpen", |_: i32| 1)?;
    linker.func_wrap("env", "GprxExtDataClose", |_: i32| 1)?;
    linker.func_wrap("env", "GprxExtDataGetSize", |mut caller: Caller<'_, Host>, _: i32, low: i32, high: i32| {
        let size = (caller.data().capture.len() as u64).to_le_bytes();
        let memory = memory_of(&caller)?;
        memory.write(&mut caller, low as u32 as usize, &size[..4])?;
        memory.write(&mut caller, high as u32 as usize, &size[4..])?;
        Ok::<i32, Error>(1)
    })?;
    linker.func_wrap("env", "GprxExtDataRead", |mut caller: Caller<'_, Host>, _: i32, to: i32, block: i32, low: i32, high: i32, size: i32| {
        let memory = memory_of(&caller)?;
        let (bytes, host) = memory.data_and_store_mut(&mut caller);
        let from = u64::from(low as u32) | u64::from(high as u32) << 32;
        let part = usize::try_from(from).ok().zip(usize::try_from(size).ok()).filter(|_| block == 0);
        let source = part.and_then(|(from, size)| host.capture.get(from..from.checked_add(size)?));
        let target = part.and_then(|(_, size)| bytes.get_mut(to as u32 as usize..(to as u32 as usize).checked_add(size)?));
        let (Some(source), Some(target)) = (source, target) else { return Ok::<i32, Error>(0) };
        target.copy_from_slice(source);
        Ok(size)
    })?;
    linker.func_wrap("env", "LibMpExtConsoleLog", |caller: Caller<'_, Host>, _: i32, at: i32, size: i32| {
        let message = memory_of(&caller)?.data(&caller).get(at as u32 as usize..).map(|rest| String::from_utf8_lossy(&rest[..rest.len().min(size as u32 as usize)]).into_owned());
        eprintln!("LibMP: {}", message.unwrap_or_default());
        Ok::<(), Error>(())
    })?;
    Ok(linker)
}

impl Session {
    /// None when LibMP does not accept the file.
    pub fn open(capture: Vec<u8>) -> Result<Option<Self>> {
        let module = module();
        let mut store = Store::new(module.engine(), Host { capture });
        let instance = imports().and_then(|linker| linker.instantiate_and_start(&mut store, module)).map_err(failed)?;
        let memory = instance.get_memory(&store, "memory").ok_or("LibMP has no memory")?;
        let step = instance.get_typed_func(&store, "MpStepLogIterator").map_err(failed)?;
        let mut session = Self { store, instance, memory, step, at: 0, timers: HashMap::new(), threads: HashMap::new() };
        session.call("MpInit", &[])?;
        session.call("MpUseControlChannel", &[0])?;
        session.at = session.call("MpOpenFromExternalDataTrusted", &[1, 0, 0])?;
        if session.at == 0 {
            return Ok(None);
        }
        session.call("MpEnableObjectCache", &[session.at, 1, 1, 1, 1])?;
        Ok(Some(session))
    }

    fn call(&mut self, name: &str, args: &[i32]) -> Result<i32> {
        let function = self.instance.get_func(&self.store, name).ok_or_else(|| format!("LibMP has no {name}"))?;
        let args: Vec<Val> = args.iter().map(|n| Val::I32(*n)).collect();
        let mut results = vec![Val::I32(0); function.ty(&self.store).results().len()];
        function.call(&mut self.store, &args, &mut results).map_err(failed)?;
        Ok(results.first().and_then(Val::i32).unwrap_or(0))
    }
    /// A function about this session.
    fn ask(&mut self, name: &str, args: &[i32]) -> Result<i32> {
        self.call(name, &[&[self.at], args].concat())
    }
    fn number(&mut self, name: &str) -> Result<u32> {
        self.ask(name, &[]).map(|n| n as u32)
    }

    // --- memory -----------------------------------------------------------------------------------

    /// Zeros outside the memory.
    fn bytes<const N: usize>(&self, at: i32) -> [u8; N] {
        let at = at as u32 as usize;
        self.memory.data(&self.store).get(at..at + N).and_then(|b| b.try_into().ok()).unwrap_or([0; N])
    }
    fn u32(&self, at: i32) -> u32 {
        u32::from_le_bytes(self.bytes(at))
    }
    fn u64(&self, at: i32) -> u64 {
        u64::from_le_bytes(self.bytes(at))
    }
    /// The FlatBuffers table behind a pointer to its offset.
    fn table(&self, pointer: i32) -> Option<i32> {
        (pointer != 0).then(|| pointer.wrapping_add(self.u32(pointer) as i32))
    }
    /// Where a table holds its field number `index`.
    fn field(&self, table: i32, index: i32) -> Option<i32> {
        let (layout, slot) = (table.wrapping_sub(self.u32(table) as i32), 4 + index * 2);
        let short = |at: i32| i32::from(u16::from_le_bytes(self.bytes(at)));
        Some(short(layout + slot)).filter(|offset| slot < short(layout) && *offset != 0).map(|offset| table + offset)
    }
    fn number_in(&self, table: i32, index: i32) -> u32 {
        self.field(table, index).map_or(0, |at| self.u32(at))
    }
    fn tick_in(&self, table: i32, index: i32) -> u64 {
        self.field(table, index).map_or(0, |at| self.u64(at))
    }
    fn flag_in(&self, table: i32, index: i32) -> bool {
        self.field(table, index).is_some_and(|at| self.bytes::<1>(at) != [0])
    }
    fn text_in(&self, table: i32, index: i32) -> String {
        let Some(at) = self.field(table, index) else { return String::new() };
        let start = at.wrapping_add(self.u32(at) as i32);
        let (from, size) = (start as u32 as usize + 4, self.u32(start) as usize);
        self.memory.data(&self.store).get(from..from.saturating_add(size)).map_or_else(String::new, |b| String::from_utf8_lossy(b).into_owned())
    }

    // --- the capture ------------------------------------------------------------------------------

    pub fn is_valid(&mut self) -> Result<bool> {
        Ok(self.number("MpIsSessionValid")? != 0)
    }
    /// The versions of LibMP and of the capture's data format.
    pub fn versions(&mut self) -> Result<(u32, u32)> {
        Ok((self.call("MpGetLibraryVersion", &[])? as u32, self.number("MpGetSessionDataFormatVersion")?))
    }
    /// Milliseconds for each CPU tick and each GPU tick.
    pub fn clock(&mut self) -> Result<Option<(f64, f64)>> {
        let at = self.ask("MpGetGlobalDesc", &[])?;
        let float = |at: i32| f64::from(f32::from_le_bytes(self.bytes(at)));
        Ok((at != 0).then(|| (float(at), float(at + 4))))
    }

    fn items<T>(&mut self, array: i32, getter: &str, read: impl Fn(&Self, i32) -> T) -> Result<Vec<T>> {
        let mut items = vec![];
        if array != 0 {
            for i in 0..self.call("MpGetArraySize", &[array])? {
                let item = self.ask(getter, &[array, i])?;
                items.push(read(self, item));
            }
            self.call("MpReleaseArray", &[array])?;
        }
        Ok(items)
    }
    fn ids(&mut self, array: i32) -> Result<Vec<u32>> {
        self.items(array, "MpGetIdFromArray", |_, id| id as u32)
    }
    pub fn timer_ids(&mut self) -> Result<Vec<u32>> {
        let array = self.ask("MpGetTimerIds", &[])?;
        self.ids(array)
    }
    pub fn thread_ids(&mut self) -> Result<Vec<u32>> {
        let array = self.ask("MpGetThreadIds", &[])?;
        self.ids(array)
    }
    /// The groups whose name fits `mask`, in any case.
    pub fn groups_like(&mut self, mask: &str) -> Result<Vec<u32>> {
        let stack = self.call("emscripten_stack_get_current", &[])?;
        let at = self.call("_emscripten_stack_alloc", &[mask.len() as i32 + 1])?;
        self.memory.write(&mut self.store, at as u32 as usize, format!("{mask}\0").as_bytes()).map_err(|e| failed(e.into()))?;
        let array = self.ask("MpFindGroupIds", &[at, 0])?;
        self.call("_emscripten_stack_restore", &[stack])?;
        self.ids(array)
    }

    /// The first and last frame of each segment of the first track. A capture without segments has none.
    pub fn segments(&mut self) -> Result<Vec<(u32, u32)>> {
        if self.number("MpGetTrackCount")? == 0 || self.ask("MpSelectTrack", &[0])? == 0 {
            return Ok(vec![]);
        }
        let array = self.ask("MpGetSegments", &[0])?;
        self.items(array, "MpGetSegmentDescFromArray", |own, at| (own.u32(at + 16), own.u32(at + 20)))
    }
    pub fn select_segment(&mut self, index: u32) -> Result<()> {
        self.ask("MpSelectSegment", &[index as i32]).map(|_| ())
    }
    pub fn frame_bounds(&mut self) -> Result<(u32, u32)> {
        Ok((self.number("MpGetFrameIdMin")?, self.number("MpGetFrameIdMax")?))
    }
    pub fn frame(&mut self, id: u32) -> Result<Option<Frame>> {
        let at = self.ask("MpGetFrameDesc", &[id as i32])?;
        Ok(self.table(at).map(|t| Frame {
            id, absolute: self.number_in(t, 1), start: self.tick_in(t, 2), end: self.tick_in(t, 3), paused: self.flag_in(t, 8), incomplete: self.flag_in(t, 9),
        }))
    }

    pub fn timer(&mut self, id: u32) -> Result<Rc<Timer>> {
        if let Some(known) = self.timers.get(&id) {
            return Ok(known.clone());
        }
        let at = self.ask("MpGetTimerDesc", &[id as i32])?;
        let (mut timer, mut group) = (Timer { name: String::new(), group: None, is_user: false }, None);
        if let Some(t) = self.table(at) {
            timer = Timer { name: self.text_in(t, 1), group: None, is_user: self.flag_in(t, 4) };
            group = Some(self.number_in(t, 2));
        }
        if timer.name.is_empty() {
            timer.name = id.to_string();
        }
        if let Some(group) = group {
            let at = self.ask("MpGetGroupDesc", &[group as i32])?;
            timer.group = self.table(at).map(|t| self.text_in(t, 1)).filter(|name| !name.is_empty()).or_else(|| Some(group.to_string()));
        }
        let timer = Rc::new(timer);
        self.timers.insert(id, timer.clone());
        Ok(timer)
    }
    pub fn thread(&mut self, id: u32) -> Result<Rc<Thread>> {
        if let Some(known) = self.threads.get(&id) {
            return Ok(known.clone());
        }
        let at = self.ask("MpGetThreadDesc", &[id as i32])?;
        let table = self.table(at);
        let name = table.map(|t| self.text_in(t, 1).trim().to_string()).filter(|name| !name.is_empty()).unwrap_or_else(|| id.to_string());
        let thread = Rc::new(Thread { name, is_gpu: table.is_some_and(|t| self.flag_in(t, 3)) });
        self.threads.insert(id, thread.clone());
        Ok(thread)
    }

    // --- events -----------------------------------------------------------------------------------

    /// Scope events of all frames that were not paused, limited to `groups` unless it is empty.
    pub fn events(&mut self, include_gpu: bool, groups: &[u32]) -> Result<Events> {
        let at = self.ask("MpCreateLogIterator", &[])?;
        // A FlatBuffers LogIteratorConfig: the offset of the table, the layout with 15 fields, the table, the group ids.
        let mut layout = [0u16; 17];
        layout[0] = 34; // the size of the layout
        layout[1] = 12; // and of the table
        (layout[4], layout[5], layout[6], layout[7]) = (4, 5, 6, 7); // skip GPU threads, events, paused frames, frame boundaries
        layout[14] = 8; // group ids
        let mut config = 40u32.to_le_bytes().to_vec();
        config.extend(layout.iter().flat_map(|n| n.to_le_bytes()));
        config.extend([0, 0]);
        config.extend(36u32.to_le_bytes()); // from the table back to its layout
        config.extend([u8::from(!include_gpu), 1, 1, 1]);
        config.extend(4u32.to_le_bytes()); // to the ids
        config.extend((groups.len() as u32).to_le_bytes());
        config.extend(groups.iter().flat_map(|id| id.to_le_bytes()));
        let target = self.call("MpGetLogIteratorConfigBuffer", &[at, config.len() as i32])?;
        if target != 0 {
            self.memory.write(&mut self.store, target as u32 as usize, &config).map_err(|e| failed(e.into()))?;
            self.call("MpConfigureLogIterator", &[at, 0])?;
        }
        let state = self.call("MpGetLogIteratorState", &[at])?;
        Ok(Events { at, state })
    }
    pub fn rewind(&mut self, events: Events, first: u32, last: u32) -> Result<()> {
        self.call("MpRewindLogIteratorTo", &[events.at, first as i32, last as i32]).map(|_| ())
    }
    pub fn next(&mut self, events: Events) -> Result<Option<Event>> {
        if self.step.call(&mut self.store, events.at).map_err(failed)? == 0 {
            return Ok(None);
        }
        let state: [u8; 96] = self.bytes(events.state);
        let number = |at: usize| u32::from_le_bytes([state[at], state[at + 1], state[at + 2], state[at + 3]]);
        Ok(Some(Event {
            frame: number(24), thread: number(40), is_gpu: state[44] != 0, timer: number(56),
            tick: u64::from(number(64)) | u64::from(number(68)) << 32, enters: state[89] != 0, leaves: state[90] != 0,
        }))
    }
    pub fn close_events(&mut self, events: Events) -> Result<()> {
        self.call("MpDeleteLogIterator", &[events.at]).map(|_| ())
    }
}
