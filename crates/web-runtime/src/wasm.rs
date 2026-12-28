//! `WebAssembly` host bridge (`Module`, `Instance`, `Memory`, `compile`, `instantiate`, `instantiateStreaming`)
//! powered by `wasmi`, including JS function imports (`Extern::Func`) and bidirectional `Memory`.

use std::{cell::RefCell, rc::Rc};

use boa_engine::{
    Context, JsArgs, JsData, JsNativeError, JsResult, JsValue, NativeFunction,
    gc::{Finalize, Trace},
    js_string,
    object::{
        FunctionObjectBuilder, JsObject, ObjectInitializer,
        builtins::{JsArrayBuffer, JsPromise, JsTypedArray},
    },
    property::Attribute,
};
use wasmi::{Engine, Error as WasmiError, Extern, Func, Linker, Memory, MemoryType, Module, Store, Val, core::ValType};

pub struct WasmHostData {
    context_ptr: *mut Context,
    imported_fns: Vec<JsObject>,
}

impl Default for WasmHostData {
    fn default() -> Self {
        Self {
            context_ptr: std::ptr::null_mut(),
            imported_fns: Vec::new(),
        }
    }
}

#[derive(Clone, JsData, Trace, Finalize)]
struct WasmModuleData {
    #[unsafe_ignore_trace]
    engine: Engine,
    #[unsafe_ignore_trace]
    module: Module,
}

#[derive(Clone)]
struct WasmMemoryInner {
    store: Rc<RefCell<Store<WasmHostData>>>,
    memory: Memory,
    js_buffer: Rc<RefCell<Option<JsObject>>>,
}

impl Finalize for WasmMemoryInner {}
unsafe impl Trace for WasmMemoryInner {
    boa_engine::gc::empty_trace!();
}

impl WasmMemoryInner {
    fn sync_to_js(&self, context: &mut Context) -> JsResult<JsObject> {
        let store = self.store.borrow();
        let data = self.memory.data(&*store);
        let mut buf_slot = self.js_buffer.borrow_mut();
        if let Some(existing) = buf_slot.as_ref()
            && let Ok(ab) = JsArrayBuffer::from_object(existing.clone())
            && let Some(mut slice) = ab.data_mut()
            && slice.len() == data.len()
        {
            slice.copy_from_slice(data);
            return Ok(existing.clone());
        }
        let ab = JsArrayBuffer::new(data.len(), context)?;
        if let Some(mut dst) = ab.data_mut() {
            dst.copy_from_slice(data);
        }
        let obj: JsObject = ab.into();
        *buf_slot = Some(obj.clone());
        Ok(obj)
    }

    fn sync_from_js(&self) {
        if let Some(existing) = self.js_buffer.borrow().as_ref()
            && let Ok(ab) = JsArrayBuffer::from_object(existing.clone())
            && let Some(slice) = ab.data()
        {
            let mut store = self.store.borrow_mut();
            let mem_data = self.memory.data_mut(&mut *store);
            if mem_data.len() == slice.len() {
                mem_data.copy_from_slice(&slice);
            }
        }
    }
}

#[derive(Clone, JsData, Trace, Finalize)]
struct WasmMemoryData {
    #[unsafe_ignore_trace]
    inner: WasmMemoryInner,
}

fn extract_wasm_bytes(val: &JsValue, context: &mut Context) -> JsResult<Vec<u8>> {
    let obj = val.as_object().ok_or_else(|| {
        JsNativeError::typ().with_message("expected ArrayBuffer or TypedArray for WebAssembly bytes")
    })?;
    if let Ok(ab) = JsArrayBuffer::from_object(obj.clone()) {
        let data = ab
            .data()
            .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
        return Ok(data.to_vec());
    }
    if let Ok(ta) = JsTypedArray::from_object(obj) {
        let byte_offset = ta.byte_offset(context)?;
        let byte_length = ta.byte_length(context)?;
        let buf_val = ta.buffer(context)?;
        let buf_obj = buf_val.as_object().ok_or_else(|| {
            JsNativeError::typ().with_message("TypedArray has no backing buffer")
        })?;
        let ab = JsArrayBuffer::from_object(buf_obj)?;
        let data = ab
            .data()
            .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
        return Ok(data[byte_offset..byte_offset + byte_length].to_vec());
    }
    Err(JsNativeError::typ()
        .with_message("expected ArrayBuffer or TypedArray")
        .into())
}

fn js_to_wasm_val(val: &JsValue, ty: ValType, context: &mut Context) -> JsResult<Val> {
    match ty {
        ValType::I32 => Ok(Val::I32(val.to_i32(context)?)),
        ValType::I64 => Ok(Val::I64(val.to_number(context)? as i64)),
        ValType::F32 => Ok(Val::F32((val.to_number(context)? as f32).into())),
        ValType::F64 => Ok(Val::F64(val.to_number(context)?.into())),
        _ => Err(JsNativeError::typ()
            .with_message(format!("unsupported WASM parameter type: {ty:?}"))
            .into()),
    }
}

fn wasm_to_js_val(val: &Val) -> JsValue {
    match val {
        Val::I32(v) => JsValue::from(*v),
        Val::I64(v) => JsValue::from(*v as f64),
        Val::F32(v) => JsValue::from(f64::from(f32::from(*v))),
        Val::F64(v) => JsValue::from(f64::from(*v)),
        _ => JsValue::undefined(),
    }
}

fn build_memory_object(inner: WasmMemoryInner, context: &mut Context) -> JsResult<JsObject> {
    let inner_for_buf = inner.clone();
    let buffer_getter = NativeFunction::from_copy_closure_with_captures(
        |_, _, mem, ctx| {
            let ab = mem.sync_to_js(ctx)?;
            Ok(JsValue::from(ab))
        },
        inner_for_buf,
    )
    .to_js_function(context.realm());

    let inner_for_grow = inner.clone();
    let grow_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, mem, ctx| {
            mem.sync_from_js();
            let delta = args.get_or_undefined(0).to_u32(ctx)?;
            let prev = {
                let mut store = mem.store.borrow_mut();
                mem.memory
                    .grow(&mut *store, delta)
                    .map_err(|e| JsNativeError::range().with_message(format!("Memory.grow failed: {e}")))?
            };
            *mem.js_buffer.borrow_mut() = None;
            let _ = mem.sync_to_js(ctx)?;
            Ok(JsValue::from(prev as f64))
        },
        inner_for_grow,
    );

    let obj = ObjectInitializer::with_native_data(WasmMemoryData { inner }, context)
        .accessor(
            js_string!("buffer"),
            Some(buffer_getter),
            None,
            Attribute::CONFIGURABLE,
        )
        .function(grow_fn, js_string!("grow"), 1)
        .build();
    Ok(obj)
}

fn instantiate_module(
    mod_data: &WasmModuleData,
    import_obj: &JsValue,
    context: &mut Context,
) -> JsResult<JsObject> {
    let mut store = Store::new(&mod_data.engine, WasmHostData::default());
    let mut linker = Linker::<WasmHostData>::new(&mod_data.engine);

    if let Some(imports) = import_obj.as_object() {
        for imp in mod_data.module.imports() {
            let mod_name = imp.module();
            let field_name = imp.name();
            let ns_val = imports.get(js_string!(mod_name), context)?;
            let ns_obj = ns_val.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message(format!("missing import module `{mod_name}`"))
            })?;
            let item_val = ns_obj.get(js_string!(field_name), context)?;

            if let wasmi::ExternType::Memory(_) = imp.ty()
                && let Some(item_obj) = item_val.as_object()
                && let Some(mem_data) = item_obj.downcast_ref::<WasmMemoryData>()
            {
                let _ = linker.define(mod_name, field_name, mem_data.inner.memory);
            } else if let wasmi::ExternType::Func(func_ty) = imp.ty()
                && let Some(cb_obj) = item_val.as_object().filter(|o| o.is_callable())
            {
                let fn_idx = store.data().imported_fns.len();
                store.data_mut().imported_fns.push(cb_obj);
                let result_tys = func_ty.results().to_vec();
                let host_fn = Func::new(
                    &mut store,
                    func_ty.clone(),
                    move |caller, params, results| {
                        let ctx_ptr = caller.data().context_ptr;
                        if ctx_ptr.is_null() {
                            return Err(WasmiError::new("JS host context unavailable during WASM call"));
                        }
                        let js_fn = caller.data().imported_fns[fn_idx].clone();
                        // SAFETY: `context_ptr` is set exclusively for the synchronous duration of
                        // `ExportedFuncState` invocation on the single JS host thread.
                        let ctx = unsafe { &mut *ctx_ptr };
                        let js_args: Vec<JsValue> = params.iter().map(wasm_to_js_val).collect();
                        let ret = js_fn
                            .call(&JsValue::undefined(), &js_args, ctx)
                            .map_err(|e| WasmiError::new(format!("JS import threw: {e}")))?;
                        if let Some((first_out, first_ty)) = results.first_mut().zip(result_tys.first()) {
                            *first_out = js_to_wasm_val(&ret, *first_ty, ctx)
                                .map_err(|e| WasmiError::new(format!("JS import return error: {e}")))?;
                        }
                        Ok(())
                    },
                );
                let _ = linker.define(mod_name, field_name, host_fn);
            }
        }
    }

    store.data_mut().context_ptr = context as *mut Context;
    let instance_res = linker
        .instantiate(&mut store, &mod_data.module)
        .and_then(|pre| pre.start(&mut store));
    store.data_mut().context_ptr = std::ptr::null_mut();

    let instance = instance_res.map_err(|err| {
        JsNativeError::error().with_message(format!("WebAssembly instantiation error: {err}"))
    })?;

    let store_rc = Rc::new(RefCell::new(store));

    let mut exported_memories: Vec<WasmMemoryInner> = Vec::new();
    let mut mem_objects: Vec<(String, JsObject)> = Vec::new();

    let export_names: Vec<(String, Extern)> = instance
        .exports(&*store_rc.borrow())
        .map(|e| (e.name().to_string(), e.into_extern()))
        .collect();

    for (name, ext) in &export_names {
        if let Extern::Memory(mem) = ext {
            let inner = WasmMemoryInner {
                store: store_rc.clone(),
                memory: *mem,
                js_buffer: Rc::new(RefCell::new(None)),
            };
            exported_memories.push(inner.clone());
            let mem_obj = build_memory_object(inner, context)?;
            mem_objects.push((name.clone(), mem_obj));
        }
    }

    let mut exports_init = ObjectInitializer::new(context);
    for (name, mem_obj) in mem_objects {
        exports_init.property(
            js_string!(name),
            mem_obj,
            Attribute::READONLY | Attribute::ENUMERABLE,
        );
    }

    #[derive(Clone)]
    struct ExportedFuncState {
        store: Rc<RefCell<Store<WasmHostData>>>,
        func: wasmi::Func,
        memories: Vec<WasmMemoryInner>,
    }
    impl Finalize for ExportedFuncState {}
    unsafe impl Trace for ExportedFuncState {
        boa_engine::gc::empty_trace!();
    }

    for (name, ext) in export_names {
        match ext {
            Extern::Func(func) => {
                let param_len = func.ty(&*store_rc.borrow()).params().len();
                let st = ExportedFuncState {
                    store: store_rc.clone(),
                    func,
                    memories: exported_memories.clone(),
                };
                let f = NativeFunction::from_copy_closure_with_captures(
                    |_, args, state, ctx| {
                        for m in &state.memories {
                            m.sync_from_js();
                        }
                        let (param_tys, result_len) = {
                            let store = state.store.borrow();
                            let ty = state.func.ty(&*store);
                            (ty.params().to_vec(), ty.results().len())
                        };
                        let mut wasm_args = Vec::with_capacity(param_tys.len());
                        for (i, ty) in param_tys.iter().enumerate() {
                            wasm_args.push(js_to_wasm_val(args.get_or_undefined(i), *ty, ctx)?);
                        }
                        let mut results = vec![Val::I32(0); result_len];
                        {
                            let mut store = state.store.borrow_mut();
                            store.data_mut().context_ptr = ctx as *mut Context;
                            let call_res = state.func.call(&mut *store, &wasm_args, &mut results);
                            store.data_mut().context_ptr = std::ptr::null_mut();
                            call_res.map_err(|e| {
                                JsNativeError::error()
                                    .with_message(format!("WebAssembly runtime error: {e}"))
                            })?;
                        }
                        for m in &state.memories {
                            let _ = m.sync_to_js(ctx);
                        }
                        Ok(match results.first() {
                            Some(v) => wasm_to_js_val(v),
                            None => JsValue::undefined(),
                        })
                    },
                    st,
                );
                exports_init.function(f, js_string!(name), param_len);
            }
            Extern::Global(g) => {
                let val = g.get(&*store_rc.borrow());
                exports_init.property(
                    js_string!(name),
                    wasm_to_js_val(&val),
                    Attribute::READONLY | Attribute::ENUMERABLE,
                );
            }
            Extern::Memory(_) | Extern::Table(_) => {}
        }
    }

    let exports_obj = exports_init.build();
    let inst_obj = ObjectInitializer::new(context)
        .property(
            js_string!("exports"),
            exports_obj,
            Attribute::READONLY | Attribute::ENUMERABLE,
        )
        .build();
    Ok(inst_obj)
}

/// Register `globalThis.WebAssembly`.
pub fn register(context: &mut Context) -> JsResult<()> {
    let module_ctor_fn = NativeFunction::from_copy_closure(|_, args, ctx| {
        let bytes = extract_wasm_bytes(args.get_or_undefined(0), ctx)?;
        let engine = Engine::default();
        let module = Module::new(&engine, &bytes).map_err(|e| {
            JsNativeError::error().with_message(format!("CompileError: {e}"))
        })?;
        let obj = ObjectInitializer::with_native_data(WasmModuleData { engine, module }, ctx)
            .build();
        Ok(obj.into())
    });
    let module_ctor = FunctionObjectBuilder::new(context.realm(), module_ctor_fn)
        .name(js_string!("Module"))
        .length(1)
        .constructor(true)
        .build();

    let instance_ctor_fn = NativeFunction::from_copy_closure(|_, args, ctx| {
        let mod_obj = args.get_or_undefined(0).as_object().ok_or_else(|| {
            JsNativeError::typ().with_message("WebAssembly.Instance requires a WebAssembly.Module")
        })?;
        let mod_data = mod_obj
            .downcast_ref::<WasmModuleData>()
            .ok_or_else(|| {
                JsNativeError::typ()
                    .with_message("WebAssembly.Instance requires a WebAssembly.Module")
            })?
            .clone();
        let inst = instantiate_module(&mod_data, args.get_or_undefined(1), ctx)?;
        Ok(inst.into())
    });
    let instance_ctor = FunctionObjectBuilder::new(context.realm(), instance_ctor_fn)
        .name(js_string!("Instance"))
        .length(1)
        .constructor(true)
        .build();

    let memory_ctor_fn = NativeFunction::from_copy_closure(|_, args, ctx| {
        let desc = args.get_or_undefined(0).as_object().ok_or_else(|| {
            JsNativeError::typ().with_message("WebAssembly.Memory requires descriptor object")
        })?;
        let initial = desc.get(js_string!("initial"), ctx)?.to_u32(ctx)?;
        let max_val = desc.get(js_string!("maximum"), ctx)?;
        let maximum = if max_val.is_undefined() {
            None
        } else {
            Some(max_val.to_u32(ctx)?)
        };
        let engine = Engine::default();
        let mut store = Store::new(&engine, WasmHostData::default());
        let mem_ty = MemoryType::new(initial, maximum).map_err(|e| {
            JsNativeError::range().with_message(format!("invalid MemoryType: {e}"))
        })?;
        let memory = Memory::new(&mut store, mem_ty).map_err(|e| {
            JsNativeError::error().with_message(format!("Memory allocation failed: {e}"))
        })?;
        let inner = WasmMemoryInner {
            store: Rc::new(RefCell::new(store)),
            memory,
            js_buffer: Rc::new(RefCell::new(None)),
        };
        let obj = build_memory_object(inner, ctx)?;
        Ok(obj.into())
    });
    let memory_ctor = FunctionObjectBuilder::new(context.realm(), memory_ctor_fn)
        .name(js_string!("Memory"))
        .length(1)
        .constructor(true)
        .build();

    let compile_fn = NativeFunction::from_copy_closure(|_, args, ctx| {
        let res = (|| -> JsResult<JsValue> {
            let bytes = extract_wasm_bytes(args.get_or_undefined(0), ctx)?;
            let engine = Engine::default();
            let module = Module::new(&engine, &bytes)
                .map_err(|e| JsNativeError::error().with_message(format!("CompileError: {e}")))?;
            let obj = ObjectInitializer::with_native_data(WasmModuleData { engine, module }, ctx)
                .build();
            Ok(obj.into())
        })();
        match res {
            Ok(m) => Ok(JsPromise::resolve(m, ctx)?.into()),
            Err(e) => Ok(JsPromise::reject(e, ctx)?.into()),
        }
    });

    let instantiate_fn = NativeFunction::from_copy_closure(|_, args, ctx| {
        let source = args.get_or_undefined(0);
        let imports = args.get_or_undefined(1);

        if let Some(obj) = source.as_object()
            && let Some(mod_data) = obj.downcast_ref::<WasmModuleData>().map(|d| d.clone())
        {
            return match instantiate_module(&mod_data, imports, ctx) {
                Ok(inst) => Ok(JsPromise::resolve(JsValue::from(inst), ctx)?.into()),
                Err(e) => Ok(JsPromise::reject(e, ctx)?.into()),
            };
        }

        let res = (|| -> JsResult<JsValue> {
            let bytes = extract_wasm_bytes(source, ctx)?;
            let engine = Engine::default();
            let module = Module::new(&engine, &bytes)
                .map_err(|e| JsNativeError::error().with_message(format!("CompileError: {e}")))?;
            let mod_data = WasmModuleData { engine, module };
            let inst_obj = instantiate_module(&mod_data, imports, ctx)?;
            let mod_obj = ObjectInitializer::with_native_data(mod_data, ctx).build();
            let out = ObjectInitializer::new(ctx)
                .property(js_string!("module"), mod_obj, Attribute::READONLY)
                .property(js_string!("instance"), inst_obj, Attribute::READONLY)
                .build();
            Ok(out.into())
        })();

        match res {
            Ok(v) => Ok(JsPromise::resolve(v, ctx)?.into()),
            Err(e) => Ok(JsPromise::reject(e, ctx)?.into()),
        }
    });

    let wasm_obj = ObjectInitializer::new(context)
        .property(js_string!("Module"), module_ctor, Attribute::READONLY)
        .property(js_string!("Instance"), instance_ctor, Attribute::READONLY)
        .property(js_string!("Memory"), memory_ctor, Attribute::READONLY)
        .function(compile_fn, js_string!("compile"), 1)
        .function(instantiate_fn, js_string!("instantiate"), 1)
        .build();

    context.register_global_property(
        js_string!("WebAssembly"),
        wasm_obj,
        Attribute::WRITABLE | Attribute::CONFIGURABLE,
    )?;

    context.eval(boa_engine::Source::from_bytes(
        r#"
        WebAssembly.instantiateStreaming = async function (source, importObject) {
            const response = await source;
            const buffer = await response.arrayBuffer();
            return WebAssembly.instantiate(buffer, importObject);
        };
        "#,
    ))?;

    Ok(())
}
