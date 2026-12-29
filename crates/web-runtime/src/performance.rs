//! `performance` Web API (`now`, `mark`, `measure`, `getEntriesByName`, `getEntriesByType`).

use std::{cell::RefCell, rc::Rc, time::Instant};

use boa_engine::{
    Context, JsArgs, JsResult, JsValue, NativeFunction,
    gc::{Finalize, Trace},
    js_string,
    object::{ObjectInitializer, builtins::JsArray},
    property::Attribute,
};

#[derive(Clone)]
struct PerfEntry {
    name: String,
    entry_type: String,
    start_time: f64,
    duration: f64,
}

#[derive(Clone)]
struct PerfState {
    origin: Instant,
    entries: Rc<RefCell<Vec<PerfEntry>>>,
}

impl Finalize for PerfState {}
unsafe impl Trace for PerfState {
    boa_engine::gc::empty_trace!();
}

fn entry_to_js(e: &PerfEntry, ctx: &mut Context) -> JsValue {
    ObjectInitializer::new(ctx)
        .property(js_string!("name"), js_string!(e.name.clone()), Attribute::READONLY)
        .property(
            js_string!("entryType"),
            js_string!(e.entry_type.clone()),
            Attribute::READONLY,
        )
        .property(js_string!("startTime"), e.start_time, Attribute::READONLY)
        .property(js_string!("duration"), e.duration, Attribute::READONLY)
        .build()
        .into()
}

/// Register global `performance` on `context`.
pub fn register(context: &mut Context) -> JsResult<()> {
    let state = PerfState {
        origin: Instant::now(),
        entries: Rc::new(RefCell::new(Vec::new())),
    };

    let now_fn = NativeFunction::from_copy_closure_with_captures(
        |_, _, st, _| {
            let elapsed_ms = st.origin.elapsed().as_secs_f64() * 1000.0;
            Ok(JsValue::from(elapsed_ms))
        },
        state.clone(),
    );

    let mark_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let now = st.origin.elapsed().as_secs_f64() * 1000.0;
            let entry = PerfEntry {
                name,
                entry_type: "mark".to_string(),
                start_time: now,
                duration: 0.0,
            };
            st.entries.borrow_mut().push(entry.clone());
            Ok(entry_to_js(&entry, ctx))
        },
        state.clone(),
    );

    let measure_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let now = st.origin.elapsed().as_secs_f64() * 1000.0;
            let start_name = if args.get_or_undefined(1).is_undefined() {
                None
            } else {
                Some(args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped())
            };
            let start_time = start_name
                .and_then(|sn| {
                    st.entries
                        .borrow()
                        .iter()
                        .rev()
                        .find(|e| e.name == sn)
                        .map(|e| e.start_time)
                })
                .unwrap_or(0.0);
            let entry = PerfEntry {
                name,
                entry_type: "measure".to_string(),
                start_time,
                duration: (now - start_time).max(0.0),
            };
            st.entries.borrow_mut().push(entry.clone());
            Ok(entry_to_js(&entry, ctx))
        },
        state.clone(),
    );

    let get_by_name_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let list: Vec<JsValue> = st
                .entries
                .borrow()
                .iter()
                .filter(|e| e.name == name)
                .map(|e| entry_to_js(e, ctx))
                .collect();
            Ok(JsArray::from_iter(list, ctx).into())
        },
        state.clone(),
    );

    let get_by_type_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let ty = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let list: Vec<JsValue> = st
                .entries
                .borrow()
                .iter()
                .filter(|e| e.entry_type == ty)
                .map(|e| entry_to_js(e, ctx))
                .collect();
            Ok(JsArray::from_iter(list, ctx).into())
        },
        state.clone(),
    );

    let clear_marks_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            if args.get_or_undefined(0).is_undefined() {
                st.entries.borrow_mut().retain(|e| e.entry_type != "mark");
            } else {
                let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
                st.entries
                    .borrow_mut()
                    .retain(|e| !(e.entry_type == "mark" && e.name == name));
            }
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let clear_measures_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            if args.get_or_undefined(0).is_undefined() {
                st.entries.borrow_mut().retain(|e| e.entry_type != "measure");
            } else {
                let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
                st.entries
                    .borrow_mut()
                    .retain(|e| !(e.entry_type == "measure" && e.name == name));
            }
            Ok(JsValue::undefined())
        },
        state,
    );

    let performance = ObjectInitializer::new(context)
        .function(now_fn, js_string!("now"), 0)
        .function(mark_fn, js_string!("mark"), 1)
        .function(measure_fn, js_string!("measure"), 1)
        .function(get_by_name_fn, js_string!("getEntriesByName"), 1)
        .function(get_by_type_fn, js_string!("getEntriesByType"), 1)
        .function(clear_marks_fn, js_string!("clearMarks"), 0)
        .function(clear_measures_fn, js_string!("clearMeasures"), 0)
        .build();

    context.register_global_property(
        js_string!("performance"),
        performance,
        Attribute::WRITABLE | Attribute::CONFIGURABLE,
    )?;
    Ok(())
}
