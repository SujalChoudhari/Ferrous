//! Persistent `localStorage`, `sessionStorage`, and `indexedDB` backed by `redb`.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, OnceLock, Weak},
};

use boa_engine::{
    Context, JsArgs, JsNativeError, JsResult, JsValue, NativeFunction,
    gc::{Finalize, Trace},
    job::NativeAsyncJob,
    js_string,
    object::{
        JsObject, ObjectInitializer,
        builtins::JsArray,
    },
    property::Attribute,
};
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

const LOCAL_STORAGE_TABLE: TableDefinition<&str, &str> = TableDefinition::new("local_storage");
const IDB_META_TABLE: TableDefinition<&str, &str> = TableDefinition::new("idb_meta");
const IDB_DATA_TABLE: TableDefinition<&str, &str> = TableDefinition::new("idb_data");

#[derive(Clone, Serialize, Deserialize, Default)]
struct DbMeta {
    version: u64,
    stores: BTreeMap<String, StoreMeta>,
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct StoreMeta {
    key_path: Option<String>,
    auto_increment: bool,
    next_id: u64,
}

#[derive(Clone)]
struct StorageBackend {
    storage_dir: Option<PathBuf>,
    db: Rc<RefCell<Option<Arc<Database>>>>,
    session: Rc<RefCell<BTreeMap<String, String>>>,
    mem_local: Rc<RefCell<BTreeMap<String, String>>>,
    mem_idb_meta: Rc<RefCell<HashMap<String, DbMeta>>>,
    mem_idb_data: Rc<RefCell<BTreeMap<String, String>>>,
}

impl Finalize for StorageBackend {}
unsafe impl Trace for StorageBackend {
    boa_engine::gc::empty_trace!();
}

static OPEN_DBS: OnceLock<Mutex<HashMap<PathBuf, Weak<Database>>>> = OnceLock::new();

impl StorageBackend {
    fn open(storage_dir: Option<&Path>) -> JsResult<Self> {
        Ok(Self {
            storage_dir: storage_dir.map(Path::to_path_buf),
            db: Rc::new(RefCell::new(None)),
            session: Rc::new(RefCell::new(BTreeMap::new())),
            mem_local: Rc::new(RefCell::new(BTreeMap::new())),
            mem_idb_meta: Rc::new(RefCell::new(HashMap::new())),
            mem_idb_data: Rc::new(RefCell::new(BTreeMap::new())),
        })
    }

    fn ensure_db(&self) -> Option<Arc<Database>> {
        if let Some(existing) = self.db.borrow().as_ref() {
            return Some(existing.clone());
        }
        let dir = self.storage_dir.as_ref()?;
        std::fs::create_dir_all(dir).ok()?;
        let db_path = dir.join("ferrous_storage.redb");
        let registry = OPEN_DBS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = registry.lock().unwrap();
        let arc = if let Some(existing) = guard.get(&db_path).and_then(Weak::upgrade) {
            existing
        } else {
            let db = Database::create(&db_path).ok()?;
            let write_txn = db.begin_write().ok()?;
            {
                let _ = write_txn.open_table(LOCAL_STORAGE_TABLE).ok()?;
                let _ = write_txn.open_table(IDB_META_TABLE).ok()?;
                let _ = write_txn.open_table(IDB_DATA_TABLE).ok()?;
            }
            write_txn.commit().ok()?;
            let arc = Arc::new(db);
            guard.insert(db_path, Arc::downgrade(&arc));
            arc
        };
        *self.db.borrow_mut() = Some(arc.clone());
        Some(arc)
    }

    fn kv_get(&self, persistent: bool, key: &str) -> Option<String> {
        if !persistent {
            return self.session.borrow().get(key).cloned();
        }
        if let Some(db) = self.ensure_db() {
            let r = db.begin_read().ok()?;
            let t = r.open_table(LOCAL_STORAGE_TABLE).ok()?;
            return t.get(key).ok().flatten().map(|v| v.value().to_string());
        }
        self.mem_local.borrow().get(key).cloned()
    }

    fn kv_set(&self, persistent: bool, key: &str, val: &str) {
        if !persistent {
            self.session.borrow_mut().insert(key.to_string(), val.to_string());
            return;
        }
        if let Some(db) = self.ensure_db() {
            if let Ok(w) = db.begin_write() {
                if let Ok(mut t) = w.open_table(LOCAL_STORAGE_TABLE) {
                    let _ = t.insert(key, val);
                }
                let _ = w.commit();
            }
            return;
        }
        self.mem_local.borrow_mut().insert(key.to_string(), val.to_string());
    }

    fn kv_remove(&self, persistent: bool, key: &str) {
        if !persistent {
            self.session.borrow_mut().remove(key);
            return;
        }
        if let Some(db) = self.ensure_db() {
            if let Ok(w) = db.begin_write() {
                if let Ok(mut t) = w.open_table(LOCAL_STORAGE_TABLE) {
                    let _ = t.remove(key);
                }
                let _ = w.commit();
            }
            return;
        }
        self.mem_local.borrow_mut().remove(key);
    }

    fn kv_clear(&self, persistent: bool) {
        if !persistent {
            self.session.borrow_mut().clear();
            return;
        }
        if let Some(db) = self.ensure_db() {
            if let Ok(w) = db.begin_write() {
                let _ = w.delete_table(LOCAL_STORAGE_TABLE);
                let _ = w.open_table(LOCAL_STORAGE_TABLE);
                let _ = w.commit();
            }
            return;
        }
        self.mem_local.borrow_mut().clear();
    }

    fn kv_keys(&self, persistent: bool) -> Vec<String> {
        if !persistent {
            return self.session.borrow().keys().cloned().collect();
        }
        if let Some(db) = self.ensure_db() {
            let mut out = Vec::new();
            if let Ok(r) = db.begin_read()
                && let Ok(t) = r.open_table(LOCAL_STORAGE_TABLE)
                && let Ok(iter) = t.iter()
            {
                for item in iter.flatten() {
                    out.push(item.0.value().to_string());
                }
            }
            return out;
        }
        self.mem_local.borrow().keys().cloned().collect()
    }

    fn idb_get_meta(&self, db_name: &str) -> Option<DbMeta> {
        if let Some(db) = self.ensure_db() {
            let r = db.begin_read().ok()?;
            let t = r.open_table(IDB_META_TABLE).ok()?;
            let raw = t.get(db_name).ok().flatten()?.value().to_string();
            return serde_json::from_str(&raw).ok();
        }
        self.mem_idb_meta.borrow().get(db_name).cloned()
    }

    fn idb_put_meta(&self, db_name: &str, meta: &DbMeta) {
        if let Some(db) = self.ensure_db() {
            if let Ok(raw) = serde_json::to_string(meta)
                && let Ok(w) = db.begin_write()
            {
                if let Ok(mut t) = w.open_table(IDB_META_TABLE) {
                    let _ = t.insert(db_name, raw.as_str());
                }
                let _ = w.commit();
            }
            return;
        }
        self.mem_idb_meta
            .borrow_mut()
            .insert(db_name.to_string(), meta.clone());
    }

    fn idb_put_record(&self, db_name: &str, store: &str, key: &str, val_json: &str) {
        let composite = format!("{db_name}\0{store}\0{key}");
        if let Some(db) = self.ensure_db() {
            if let Ok(w) = db.begin_write() {
                if let Ok(mut t) = w.open_table(IDB_DATA_TABLE) {
                    let _ = t.insert(composite.as_str(), val_json);
                }
                let _ = w.commit();
            }
            return;
        }
        self.mem_idb_data.borrow_mut().insert(composite, val_json.to_string());
    }

    fn idb_get_record(&self, db_name: &str, store: &str, key: &str) -> Option<String> {
        let composite = format!("{db_name}\0{store}\0{key}");
        if let Some(db) = self.ensure_db() {
            let r = db.begin_read().ok()?;
            let t = r.open_table(IDB_DATA_TABLE).ok()?;
            return t
                .get(composite.as_str())
                .ok()
                .flatten()
                .map(|v| v.value().to_string());
        }
        self.mem_idb_data.borrow().get(&composite).cloned()
    }

    fn idb_delete_record(&self, db_name: &str, store: &str, key: &str) {
        let composite = format!("{db_name}\0{store}\0{key}");
        if let Some(db) = self.ensure_db() {
            if let Ok(w) = db.begin_write() {
                if let Ok(mut t) = w.open_table(IDB_DATA_TABLE) {
                    let _ = t.remove(composite.as_str());
                }
                let _ = w.commit();
            }
            return;
        }
        self.mem_idb_data.borrow_mut().remove(&composite);
    }

    fn idb_list_records(&self, db_name: &str, store: &str) -> Vec<(String, String)> {
        let prefix = format!("{db_name}\0{store}\0");
        if let Some(db) = self.ensure_db() {
            let mut out = Vec::new();
            if let Ok(r) = db.begin_read()
                && let Ok(t) = r.open_table(IDB_DATA_TABLE)
                && let Ok(iter) = t.iter()
            {
                for item in iter.flatten() {
                    let k = item.0.value();
                    if let Some(rest) = k.strip_prefix(&prefix) {
                        out.push((rest.to_string(), item.1.value().to_string()));
                    }
                }
            }
            return out;
        }
        self.mem_idb_data
            .borrow()
            .iter()
            .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|r| (r.to_string(), v.clone())))
            .collect()
    }

    fn idb_clear_store(&self, db_name: &str, store: &str) {
        let keys: Vec<String> = self
            .idb_list_records(db_name, store)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        for k in keys {
            self.idb_delete_record(db_name, store, &k);
        }
    }
}

fn build_web_storage_object(
    backend: StorageBackend,
    persistent: bool,
    context: &mut Context,
) -> JsObject {
    let get_item = NativeFunction::from_copy_closure_with_captures(
        move |_, args, st, ctx| {
            let key = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            Ok(match st.kv_get(persistent, &key) {
                Some(v) => JsValue::from(js_string!(v)),
                None => JsValue::null(),
            })
        },
        backend.clone(),
    );

    let set_item = NativeFunction::from_copy_closure_with_captures(
        move |_, args, st, ctx| {
            let key = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let val = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            st.kv_set(persistent, &key, &val);
            Ok(JsValue::undefined())
        },
        backend.clone(),
    );

    let remove_item = NativeFunction::from_copy_closure_with_captures(
        move |_, args, st, ctx| {
            let key = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            st.kv_remove(persistent, &key);
            Ok(JsValue::undefined())
        },
        backend.clone(),
    );

    let clear = NativeFunction::from_copy_closure_with_captures(
        move |_, _, st, _| {
            st.kv_clear(persistent);
            Ok(JsValue::undefined())
        },
        backend.clone(),
    );

    let key_fn = NativeFunction::from_copy_closure_with_captures(
        move |_, args, st, ctx| {
            let idx = args.get_or_undefined(0).to_u32(ctx)? as usize;
            let keys = st.kv_keys(persistent);
            Ok(match keys.get(idx) {
                Some(k) => JsValue::from(js_string!(k.clone())),
                None => JsValue::null(),
            })
        },
        backend.clone(),
    );

    let length_getter = NativeFunction::from_copy_closure_with_captures(
        move |_, _, st, _| Ok(JsValue::from(st.kv_keys(persistent).len() as f64)),
        backend,
    )
    .to_js_function(context.realm());

    ObjectInitializer::new(context)
        .function(get_item, js_string!("getItem"), 1)
        .function(set_item, js_string!("setItem"), 2)
        .function(remove_item, js_string!("removeItem"), 1)
        .function(clear, js_string!("clear"), 0)
        .function(key_fn, js_string!("key"), 1)
        .accessor(
            js_string!("length"),
            Some(length_getter),
            None,
            Attribute::CONFIGURABLE,
        )
        .build()
}

/// Resolve default persistent storage directory (honors `FERROUS_STORAGE_DIR` if set).
pub fn default_storage_dir() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("FERROUS_STORAGE_DIR")
        && !custom.is_empty()
    {
        return Some(PathBuf::from(custom));
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        return Some(PathBuf::from(local_app_data).join("Ferrous").join("default"));
    }
    if let Some(user_profile) = std::env::var_os("USERPROFILE") {
        return Some(
            PathBuf::from(user_profile)
                .join(".ferrous")
                .join("default"),
        );
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/ferrous/default"))
}

fn schedule_callback(cb_val: JsValue, arg: JsValue, context: &mut Context) {
    if let Some(cb) = cb_val.as_object().filter(|o| o.is_callable()) {
        let job = NativeAsyncJob::new(async move |ctx| {
            let mut ctx = ctx.borrow_mut();
            cb.call(&JsValue::undefined(), &[arg], &mut ctx)
        });
        context.enqueue_job(job.into());
    }
}

/// Register `localStorage`, `sessionStorage`, and `indexedDB`.
pub fn register(context: &mut Context, storage_dir: Option<&Path>) -> JsResult<()> {
    let backend = StorageBackend::open(storage_dir)?;

    let local_storage = build_web_storage_object(backend.clone(), true, context);
    let session_storage = build_web_storage_object(backend.clone(), false, context);

    context.register_global_property(
        js_string!("localStorage"),
        local_storage,
        Attribute::WRITABLE | Attribute::CONFIGURABLE,
    )?;
    context.register_global_property(
        js_string!("sessionStorage"),
        session_storage,
        Attribute::WRITABLE | Attribute::CONFIGURABLE,
    )?;

    // Register internal __ferrous_idb_* bridge functions and clean JS IndexedDB wrapper
    let idb_open = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let req_ver = if args.get_or_undefined(1).is_undefined() {
                None
            } else {
                Some(args.get_or_undefined(1).to_u32(ctx)? as u64)
            };

            let existing = st.idb_get_meta(&name);
            let (meta, needs_upgrade, old_ver) = match existing {
                Some(m) => {
                    let target = req_ver.unwrap_or(m.version);
                    if target > m.version {
                        let old = m.version;
                        let mut updated = m;
                        updated.version = target;
                        st.idb_put_meta(&name, &updated);
                        (updated, true, old)
                    } else {
                        (m, false, 0)
                    }
                }
                None => {
                    let target = req_ver.unwrap_or(1).max(1);
                    let m = DbMeta {
                        version: target,
                        stores: BTreeMap::new(),
                    };
                    st.idb_put_meta(&name, &m);
                    (m, true, 0)
                }
            };

            let stores_arr = JsArray::from_iter(
                meta.stores.keys().map(|s| JsValue::from(js_string!(s.clone()))),
                ctx,
            );
            let obj = ObjectInitializer::new(ctx)
                .property(js_string!("version"), meta.version as f64, Attribute::READONLY)
                .property(js_string!("oldVersion"), old_ver as f64, Attribute::READONLY)
                .property(js_string!("needsUpgrade"), needs_upgrade, Attribute::READONLY)
                .property(js_string!("stores"), stores_arr, Attribute::READONLY)
                .build();
            Ok(obj.into())
        },
        backend.clone(),
    );

    let idb_create_store = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let db_name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let store_name = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let key_path = if args.get_or_undefined(2).is_null() || args.get_or_undefined(2).is_undefined() {
                None
            } else {
                Some(args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped())
            };
            let auto_inc = args.get_or_undefined(3).to_boolean();
            let mut meta = st.idb_get_meta(&db_name).unwrap_or_default();
            if meta.stores.contains_key(&store_name) {
                return Err(JsNativeError::error()
                    .with_message(format!("ObjectStore `{store_name}` already exists"))
                    .into());
            }
            meta.stores.insert(
                store_name,
                StoreMeta {
                    key_path,
                    auto_increment: auto_inc,
                    next_id: 1,
                },
            );
            st.idb_put_meta(&db_name, &meta);
            Ok(JsValue::undefined())
        },
        backend.clone(),
    );

    let idb_delete_store = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let db_name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let store_name = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let mut meta = st.idb_get_meta(&db_name).unwrap_or_default();
            meta.stores.remove(&store_name);
            st.idb_put_meta(&db_name, &meta);
            st.idb_clear_store(&db_name, &store_name);
            Ok(JsValue::undefined())
        },
        backend.clone(),
    );

    let idb_put = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let db_name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let store_name = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let key = args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped();
            let val_json = args.get_or_undefined(3).to_string(ctx)?.to_std_string_escaped();
            st.idb_put_record(&db_name, &store_name, &key, &val_json);
            Ok(JsValue::from(js_string!(key)))
        },
        backend.clone(),
    );

    let idb_get = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let db_name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let store_name = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let key = args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped();
            Ok(match st.idb_get_record(&db_name, &store_name, &key) {
                Some(raw) => JsValue::from(js_string!(raw)),
                None => JsValue::undefined(),
            })
        },
        backend.clone(),
    );

    let idb_delete = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let db_name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let store_name = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let key = args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped();
            st.idb_delete_record(&db_name, &store_name, &key);
            Ok(JsValue::undefined())
        },
        backend.clone(),
    );

    let idb_clear = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let db_name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let store_name = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            st.idb_clear_store(&db_name, &store_name);
            Ok(JsValue::undefined())
        },
        backend.clone(),
    );

    let idb_get_all = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let db_name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let store_name = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let items = st.idb_list_records(&db_name, &store_name);
            let arr = JsArray::from_iter(
                items.into_iter().map(|(_, v)| JsValue::from(js_string!(v))),
                ctx,
            );
            Ok(arr.into())
        },
        backend.clone(),
    );

    let idb_next_key = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let db_name = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let store_name = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let mut meta = st.idb_get_meta(&db_name).unwrap_or_default();
            let sm = meta.stores.get_mut(&store_name).ok_or_else(|| {
                JsNativeError::error().with_message(format!("ObjectStore `{store_name}` not found"))
            })?;
            let id = sm.next_id;
            sm.next_id += 1;
            let key_path = sm.key_path.clone();
            st.idb_put_meta(&db_name, &meta);
            let obj = ObjectInitializer::new(ctx)
                .property(js_string!("id"), id as f64, Attribute::READONLY)
                .property(
                    js_string!("keyPath"),
                    match key_path {
                        Some(kp) => JsValue::from(js_string!(kp)),
                        None => JsValue::null(),
                    },
                    Attribute::READONLY,
                )
                .build();
            Ok(obj.into())
        },
        backend,
    );

    let idb_get_store_meta = NativeFunction::from_copy_closure(|_, args, ctx| {
        let _ = args;
        let _ = ctx;
        Ok(JsValue::undefined())
    });
    let _ = idb_get_store_meta;

    let _ = schedule_callback;

    context.register_global_callable(js_string!("__ferrous_idb_open"), 2, idb_open)?;
    context.register_global_callable(js_string!("__ferrous_idb_create_store"), 4, idb_create_store)?;
    context.register_global_callable(js_string!("__ferrous_idb_delete_store"), 2, idb_delete_store)?;
    context.register_global_callable(js_string!("__ferrous_idb_put"), 4, idb_put)?;
    context.register_global_callable(js_string!("__ferrous_idb_get"), 3, idb_get)?;
    context.register_global_callable(js_string!("__ferrous_idb_delete"), 3, idb_delete)?;
    context.register_global_callable(js_string!("__ferrous_idb_clear"), 2, idb_clear)?;
    context.register_global_callable(js_string!("__ferrous_idb_get_all"), 2, idb_get_all)?;
    context.register_global_callable(js_string!("__ferrous_idb_next_key"), 2, idb_next_key)?;

    context.eval(boa_engine::Source::from_bytes(IDB_JS))?;
    Ok(())
}

const IDB_JS: &str = r#"
(function (global) {
  const idbIndexes = new Map();
  class IDBRequest {
    result = undefined;
    error = null;
    onsuccess = null;
    onerror = null;
    readyState = "pending";
    #listeners = { success: [], error: [] };

    addEventListener(type, fn) {
      if (this.#listeners[type]) this.#listeners[type].push(fn);
    }

    _succeed(val) {
      this.readyState = "done";
      this.result = val;
      const ev = { target: this, type: "success" };
      if (typeof this.onsuccess === "function") this.onsuccess(ev);
      for (const fn of this.#listeners.success) fn(ev);
    }

    _fail(err) {
      this.readyState = "done";
      this.error = err;
      const ev = { target: this, type: "error" };
      if (typeof this.onerror === "function") this.onerror(ev);
      for (const fn of this.#listeners.error) fn(ev);
    }
  }

  class IDBOpenDBRequest extends IDBRequest {
    onupgradeneeded = null;
  }

  class IDBObjectStore {
    #dbName;
    #name;
    #tx;

    constructor(dbName, name, tx) {
      this.#dbName = dbName;
      this.#name = name;
      this.#tx = tx;
    }

    get name() { return this.#name; }

    #resolveKey(value, explicitKey) {
      if (explicitKey !== undefined) return String(explicitKey);
      const info = global.__ferrous_idb_next_key(this.#dbName, this.#name);
      if (info.keyPath && value && typeof value === "object" && value[info.keyPath] !== undefined) {
        return String(value[info.keyPath]);
      }
      return String(info.id);
    }

    put(value, key) {
      const req = new IDBRequest();
      this.#tx._track(() => {
        const k = this.#resolveKey(value, key);
        global.__ferrous_idb_put(this.#dbName, this.#name, k, JSON.stringify(value));
        req._succeed(k);
      });
      return req;
    }

    add(value, key) {
      const req = new IDBRequest();
      this.#tx._track(() => {
        const k = this.#resolveKey(value, key);
        if (global.__ferrous_idb_get(this.#dbName, this.#name, k) !== undefined) {
          const err = new Error("Key already exists in object store");
          err.name = "ConstraintError";
          req._fail(err);
          return;
        }
        global.__ferrous_idb_put(this.#dbName, this.#name, k, JSON.stringify(value));
        req._succeed(k);
      });
      return req;
    }

    get(key) {
      const req = new IDBRequest();
      this.#tx._track(() => {
        const raw = global.__ferrous_idb_get(this.#dbName, this.#name, String(key));
        req._succeed(raw === undefined ? undefined : JSON.parse(raw));
      });
      return req;
    }

    delete(key) {
      const req = new IDBRequest();
      this.#tx._track(() => {
        global.__ferrous_idb_delete(this.#dbName, this.#name, String(key));
        req._succeed(undefined);
      });
      return req;
    }

    clear() {
      const req = new IDBRequest();
      this.#tx._track(() => {
        global.__ferrous_idb_clear(this.#dbName, this.#name);
        req._succeed(undefined);
      });
      return req;
    }

    getAll() {
      const req = new IDBRequest();
      this.#tx._track(() => {
        const list = global.__ferrous_idb_get_all(this.#dbName, this.#name);
        req._succeed(list.map((s) => JSON.parse(s)));
      });
      return req;
    }

    count() {
      const req = new IDBRequest();
      this.#tx._track(() => {
        const list = global.__ferrous_idb_get_all(this.#dbName, this.#name);
        req._succeed(list.length);
      });
      return req;
    }

    openCursor(range = null, direction = "next") {
      const req = new IDBRequest();
      this.#tx._track(() => {
        let rows = global.__ferrous_idb_get_all(this.#dbName, this.#name).map((s) => JSON.parse(s));
        if (direction === "prev") rows.reverse();
        let idx = 0;
        const advanceToMatch = () => {
          while (idx < rows.length) {
            const val = rows[idx];
            const k = val && typeof val === "object" && val.id !== undefined ? val.id : idx + 1;
            if (!range || !range.includes || range.includes(k)) {
              const cursor = {
                key: k,
                primaryKey: k,
                value: val,
                continue() {
                  idx++;
                  global.queueMicrotask(() => req._succeed(advanceToMatch()));
                },
              };
              return cursor;
            }
            idx++;
          }
          return null;
        };
        req._succeed(advanceToMatch());
      });
      return req;
    }

    createIndex(name, keyPath) {
      const k = `${this.#dbName}\0${this.#name}`;
      if (!idbIndexes.has(k)) idbIndexes.set(k, new Map());
      idbIndexes.get(k).set(String(name), String(keyPath));
      return { name: String(name), keyPath: String(keyPath) };
    }

    index(name) {
      const k = `${this.#dbName}\0${this.#name}`;
      const map = idbIndexes.get(k);
      const kp = (map && map.get(String(name))) || String(name);
      const dbName = this.#dbName;
      const storeName = this.#name;
      const tx = this.#tx;
      return {
        get(val) {
          const req = new IDBRequest();
          tx._track(() => {
            const rows = global.__ferrous_idb_get_all(dbName, storeName).map((s) => JSON.parse(s));
            const found = rows.find((r) => r && typeof r === "object" && r[kp] === val);
            req._succeed(found);
          });
          return req;
        },
        getAll(val) {
          const req = new IDBRequest();
          tx._track(() => {
            const rows = global.__ferrous_idb_get_all(dbName, storeName).map((s) => JSON.parse(s));
            const matched = val === undefined ? rows : rows.filter((r) => r && typeof r === "object" && r[kp] === val);
            req._succeed(matched);
          });
          return req;
        },
      };
    }
  }

  class IDBTransaction {
    #dbName;
    #pending = 0;
    #scheduled = false;
    oncomplete = null;
    onerror = null;
    onabort = null;

    constructor(dbName) {
      this.#dbName = dbName;
    }

    objectStore(name) {
      return new IDBObjectStore(this.#dbName, name, this);
    }

    _track(fn) {
      this.#pending++;
      global.queueMicrotask(() => {
        try {
          fn();
        } catch (err) {
          if (typeof this.onerror === "function") this.onerror({ target: this, error: err });
        } finally {
          this.#pending--;
          if (this.#pending === 0 && !this.#scheduled) {
            this.#scheduled = true;
            global.queueMicrotask(() => {
              if (this.#pending === 0 && typeof this.oncomplete === "function") {
                this.oncomplete({ target: this, type: "complete" });
              }
            });
          }
        }
      });
    }
  }

  class IDBDatabase {
    #name;
    #version;
    #stores;

    constructor(name, version, stores) {
      this.#name = name;
      this.#version = version;
      this.#stores = stores;
    }

    get name() { return this.#name; }
    get version() { return this.#version; }
    get objectStoreNames() { return [...this.#stores]; }

    createObjectStore(name, options = {}) {
      const keyPath = options && options.keyPath ? String(options.keyPath) : null;
      const autoIncrement = Boolean(options && options.autoIncrement);
      global.__ferrous_idb_create_store(this.#name, String(name), keyPath, autoIncrement);
      if (!this.#stores.includes(name)) this.#stores.push(name);
      return new IDBObjectStore(this.#name, String(name), new IDBTransaction(this.#name));
    }

    deleteObjectStore(name) {
      global.__ferrous_idb_delete_store(this.#name, String(name));
      this.#stores = this.#stores.filter((s) => s !== name);
    }

    transaction(_storeNames, _mode = "readonly") {
      return new IDBTransaction(this.#name);
    }

    close() {}
  }

  global.indexedDB = {
    open(name, version) {
      const req = new IDBOpenDBRequest();
      global.queueMicrotask(() => {
        try {
          const info = global.__ferrous_idb_open(String(name), version);
          const db = new IDBDatabase(String(name), info.version, info.stores);
          req.result = db;
          if (info.needsUpgrade && typeof req.onupgradeneeded === "function") {
            req.onupgradeneeded({
              target: req,
              oldVersion: info.oldVersion,
              newVersion: info.version,
            });
          }
          req._succeed(db);
        } catch (err) {
          req._fail(err);
        }
      });
      return req;
    },
  };
})(globalThis);
"#;
