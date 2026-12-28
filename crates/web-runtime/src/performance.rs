//! `performance.now()` Web API implementation.

use std::time::Instant;

use boa_engine::{
    Context, JsResult, JsValue, NativeFunction,
    gc::{Finalize, Trace},
    js_string,
    object::ObjectInitializer,
    property::Attribute,
};

#[derive(Clone)]
struct PerfOrigin(Instant);

impl Finalize for PerfOrigin {}

unsafe impl Trace for PerfOrigin {
    boa_engine::gc::empty_trace!();
}

/// Register global `performance.now()` on `context`.
pub fn register(context: &mut Context) -> JsResult<()> {
    let origin = PerfOrigin(Instant::now());
    let now_fn = NativeFunction::from_copy_closure_with_captures(
        |_, _, state, _| {
            let elapsed_ms = state.0.elapsed().as_secs_f64() * 1000.0;
            Ok(JsValue::from(elapsed_ms))
        },
        origin,
    );

    let performance = ObjectInitializer::new(context)
        .function(now_fn, js_string!("now"), 0)
        .build();

    context.register_global_property(
        js_string!("performance"),
        performance,
        Attribute::WRITABLE | Attribute::CONFIGURABLE,
    )?;
    Ok(())
}
