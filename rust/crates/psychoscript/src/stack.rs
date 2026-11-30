//! An error's `stack`, as the reference makes it: an own data property, not enumerable, whose `    at` lines are fixed
//! when the error is made and whose `name: message` header is formatted when it is first read (V8 formats on first
//! access, so a subclass constructor that sets `this.name` is in the header). Until then the property holds the lines
//! alone and has `PENDING_STACK` among its flags; any read formats it (`Vm::fix_stack`), a write replaces it.

use crate::object::*;
use crate::value::{Id, Value};
use crate::vm::{FrameKind, Vm};

/// How many frames a `stack` shows, as V8's `Error.stackTraceLimit`.
const STACK_LIMIT: usize = 10;

/// A `stack` line at a line and column of the source `label` names.
fn stack_text(label: &str, (line, column): (u32, u32), name: Option<&str>) -> String {
    match name {
        Some(n) => format!("\n    at {n} ({label}:{line}:{column})"),
        None => format!("\n    at {label}:{line}:{column}"),
    }
}

impl Vm {
    /// The program frames on the stack as `stack` lines, innermost first: a function's by its `name` (or
    /// `<anonymous>`), the program's own without one, each at the site it is at. Native and internal frames are left
    /// out; host-marked module frames are omitted when at least one non-host frame is on the stack.
    pub(crate) fn stack_trace(&mut self) -> String {
        self.stack_trace_at(None)
    }

    /// Like [`Self::stack_trace`], overriding the innermost shown frame's site with `top`, a `(source, offset)`
    /// (preserving sub-expression precision such as a member read's target, or `Runtime::program_lines` and
    /// host-module redirection). When no program frame is on the stack, falls back to a single line at `top`.
    pub(crate) fn stack_trace_at(&mut self, top: Option<(u32, u32)>) -> String {
        let program = self.format_stack(true, top);
        if !program.is_empty() {
            return program;
        }
        let all = self.format_stack(false, top);
        if !all.is_empty() {
            return all;
        }
        top.map(|(source, offset)| self.stack_line(source, offset, None))
            .unwrap_or_default()
    }

    fn format_stack(&mut self, skip_host: bool, top: Option<(u32, u32)>) -> String {
        let mut sites: Vec<(u32, u32, Option<String>)> = Vec::new();
        let only_program =
            self.program.is_some() && top.is_some_and(|(src, o)| self.in_program(src, o));
        for i in (0..self.frames.len()).rev() {
            let shown = sites.len();
            if shown == STACK_LIMIT {
                break;
            }
            let f = &self.frames[i];
            if matches!(f.kind, FrameKind::Native(..)) || f.func.is_internal {
                continue;
            }
            if skip_host && f.func.is_host {
                continue;
            }
            let Some(frame_offset) = f.func.pos.get(f.pc.saturating_sub(1)).copied() else {
                continue;
            };
            let frame_source = f.func.source;
            if only_program && shown == 0 && !self.in_program(frame_source, frame_offset) {
                continue;
            }
            let (source, offset) = if shown == 0 {
                top.unwrap_or((frame_source, frame_offset))
            } else {
                (frame_source, frame_offset)
            };
            let name = if f.func.is_program || f.func.is_module {
                None
            } else {
                let callee = self.stack.get(f.base.wrapping_sub(2)).map(|s| s.get());
                let name = match callee {
                    Some(Value::Obj(c)) if self.heap[c as usize].is_callable() => {
                        let nk = self.names.name;
                        match self.peek(c, nk) {
                            Value::Str(s) => self.text(s).to_owned(),
                            _ => String::new(),
                        }
                    }
                    _ => self.atoms.text(f.func.name).to_owned(),
                };
                Some(if name.is_empty() {
                    "<anonymous>".to_owned()
                } else {
                    name
                })
            };
            sites.push((source, offset, name));
        }
        // The lines of every frame in one pass over each source they are in: a failure the program catches is located
        // as cheaply with its callers as it was without them.
        let mut at = vec![(1, 1); sites.len()];
        let mut sources: Vec<u32> = sites.iter().map(|s| s.0).collect();
        sources.sort_unstable();
        sources.dedup();
        for source in sources {
            let (frames, offsets): (Vec<usize>, Vec<u32>) = sites
                .iter()
                .enumerate()
                .filter(|(_, s)| s.0 == source)
                .map(|(i, s)| (i, s.1))
                .unzip();
            let lines = crate::run::line_cols(self.source_code(source), &offsets);
            for (i, line) in frames.into_iter().zip(lines) {
                at[i] = line;
            }
        }
        sites
            .iter()
            .zip(at)
            .map(|((source, _, name), at)| {
                let label = self.source_name(*source).unwrap_or("<program>");
                stack_text(label, at, name.as_deref())
            })
            .collect()
    }

    /// One `stack` line for a site of the program: `at name (<module>:line:col)`, or `at <module>:line:col`.
    pub(crate) fn stack_line(&self, source: u32, offset: u32, name: Option<&str>) -> String {
        let label = self.source_name(source).unwrap_or("<program>");
        let at = crate::run::line_col(self.source_code(source), offset);
        stack_text(label, at, name)
    }

    /// Gives the new error `id` its `stack`, its lines `trace`, after the properties it has so far.
    pub(crate) fn add_stack(&mut self, id: Id, trace: String) {
        let sk = self.names.stack;
        let text = self.string_val(trace);
        self.heap[id as usize]
            .props
            .push_new(sk, text, HIDDEN | PENDING_STACK);
    }

    /// Leaves the lines of a host failure's `stack` to the handler that catches it (see `stack_caught`): until then
    /// they are undefined, which reads as none.
    pub(crate) fn stack_at_handler(&mut self, id: Id) {
        let sk = self.names.stack;
        if let Some(i) = self.heap[id as usize].props.find(sk) {
            self.heap[id as usize].props.items[i].set_value(Value::Undef);
        }
    }

    /// A handler of the frame `fi` caught `e`: a host failure's `stack` not read yet names the frame's site, where
    /// the program observed it (none in a native frame, the reference's internal code).
    pub(crate) fn stack_caught(&mut self, e: &Value, fi: usize) {
        let Value::Obj(id) = *e else { return };
        if !matches!(self.heap[id as usize].kind, Kind::Error(_)) {
            return;
        }
        let sk = self.names.stack;
        let Some(i) = self.heap[id as usize].props.find(sk) else {
            return;
        };
        let p = &self.heap[id as usize].props.items[i];
        if p.flags & PENDING_STACK == 0 || !matches!(p.value(), Value::Undef) {
            return;
        }
        let f = &self.frames[fi];
        let site = match f.kind {
            FrameKind::Native(..) => None,
            _ if f.func.is_internal => None,
            _ => f
                .func
                .pos
                .get(f.pc.saturating_sub(1))
                .copied()
                .map(|o| (f.func.source, o)),
        };
        let line = site
            .map(|(src, o)| self.stack_line(src, o, None))
            .unwrap_or_default();
        let text = self.string_val(line);
        self.heap[id as usize].props.items[i].set_value(text);
    }

    /// Points the lines of a failure's `stack` not read yet at the site `(source, offset)` it failed at and its
    /// callers, once it has one.
    pub(crate) fn locate_stack(&mut self, id: Id, source: u32, offset: u32) {
        let sk = self.names.stack;
        let Some(i) = self.heap[id as usize].props.find(sk) else {
            return;
        };
        let p = &self.heap[id as usize].props.items[i];
        if p.flags & PENDING_STACK == 0
            || !matches!(p.value(), Value::Str(s) if self.text(s).is_empty())
        {
            return;
        }
        let trace = self.stack_trace_at(Some((source, offset)));
        let text = self.string_val(trace);
        self.heap[id as usize].props.items[i].set_value(text);
    }

    /// The `stack` of `id` at its first read: its header, the error's name and message read as display reads them
    /// (a program getter runs no code and reads as undefined), then its lines, from now on its value.
    pub(crate) fn fix_stack(&mut self, id: Id, key: Atom) -> Value {
        let Some(i) = self.heap[id as usize].props.find(key) else {
            return Value::Undef;
        };
        // Undefined lines are a host failure's no handler caught.
        let trace = match self.heap[id as usize].props.items[i].value() {
            Value::Str(s) => self.text(s).to_owned(),
            _ => String::new(),
        };
        let header = crate::convert::error_to_string(self, id);
        let text = self.string_val(format!("{header}{trace}"));
        let p = &mut self.heap[id as usize].props.items[i];
        p.set_value(text);
        p.flags &= !PENDING_STACK;
        text
    }
}
