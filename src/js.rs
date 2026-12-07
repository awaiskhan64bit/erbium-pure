//! `js`: owned by agent/js. JS runtime (boa_engine) and the host bridge.
//!
//! Public API:
//! - [`HostPage`]: the host object a script sees as `erbium.document`.
//! - [`JsRuntime`]: owns one boa context; [`JsRuntime::eval`] runs a script.
//!
//! `console.log` output is captured, not printed; drain it with
//! [`JsRuntime::take_logs`].

// The module is wired into the browser by the main agent; until then nothing
// in the binary reaches this API.
#![allow(dead_code)]

use std::cell::RefCell;
use std::rc::Rc;

use boa_engine::{js_string, Context, JsValue, NativeFunction, Source};

/// The page a script can read and mutate through `erbium.document`.
///
/// Implementations must not call back into the [`JsRuntime`] from these
/// methods: the runtime holds a mutable borrow while they run.
pub trait HostPage {
    /// Current document title.
    fn title(&self) -> String;
    /// Set document title.
    fn set_title(&mut self, title: String);
}

struct HostState {
    page: Rc<RefCell<Box<dyn HostPage>>>,
    logs: Rc<RefCell<Vec<String>>>,
}

/// One JS runtime with a captured console and a host page bridge.
pub struct JsRuntime {
    context: Context,
    page: Rc<RefCell<Box<dyn HostPage>>>,
    logs: Rc<RefCell<Vec<String>>>,
}

impl JsRuntime {
    /// Create a runtime whose scripts can touch `page` as `erbium.document`.
    pub fn new(page: Box<dyn HostPage>) -> Self {
        let page = Rc::new(RefCell::new(page));
        let logs = Rc::new(RefCell::new(Vec::new()));

        let mut context = Context::default();
        context.insert_data(HostState {
            page: Rc::clone(&page),
            logs: Rc::clone(&logs),
        });

        context
            .register_global_builtin_callable(
                js_string!("__erbium_log"),
                1,
                NativeFunction::from_fn_ptr(native_log),
            )
            .expect("register __erbium_log");
        context
            .register_global_builtin_callable(
                js_string!("__erbium_title_get"),
                0,
                NativeFunction::from_fn_ptr(native_title_get),
            )
            .expect("register __erbium_title_get");
        context
            .register_global_builtin_callable(
                js_string!("__erbium_title_set"),
                1,
                NativeFunction::from_fn_ptr(native_title_set),
            )
            .expect("register __erbium_title_set");

        context
            .eval(Source::from_bytes(HOST_SHIM))
            .expect("host shim compiles");

        Self { context, page, logs }
    }

    /// Evaluate `script` and return its completion value as a string.
    ///
    /// Syntax and runtime errors are returned as `Err`, never panics.
    pub fn eval(&mut self, script: &str) -> Result<String, String> {
        let value = self
            .context
            .eval(Source::from_bytes(script))
            .map_err(|error| error.to_string())?;
        value
            .to_string(&mut self.context)
            .map(|text| text.to_std_string_escaped())
            .map_err(|error| error.to_string())
    }

    /// Drain lines captured from `console.log`.
    pub fn take_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs.borrow_mut())
    }

    /// Current host page title.
    pub fn page_title(&self) -> String {
        self.page.borrow().title()
    }
}

const HOST_SHIM: &str = r#"
globalThis.console = {
    log: (...args) => __erbium_log(args.map((arg) => String(arg)).join(" ")),
};
globalThis.erbium = { document: {} };
Object.defineProperty(erbium.document, "title", {
    get: () => __erbium_title_get(),
    set: (value) => __erbium_title_set(String(value)),
    enumerable: true,
    configurable: true,
});
"#;

fn host_state(context: &mut Context) -> Rc<RefCell<Box<dyn HostPage>>> {
    context
        .get_data::<HostState>()
        .expect("host state is installed by JsRuntime::new")
        .page
        .clone()
}

fn native_log(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> boa_engine::JsResult<JsValue> {
    let message = args
        .first()
        .cloned()
        .unwrap_or_else(JsValue::undefined)
        .to_string(context)?
        .to_std_string_escaped();
    let logs = context
        .get_data::<HostState>()
        .expect("host state is installed by JsRuntime::new")
        .logs
        .clone();
    logs.borrow_mut().push(message);
    Ok(JsValue::undefined())
}

fn native_title_get(
    _this: &JsValue,
    _args: &[JsValue],
    context: &mut Context,
) -> boa_engine::JsResult<JsValue> {
    let title = host_state(context).borrow().title();
    Ok(JsValue::from(js_string!(title)))
}

fn native_title_set(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> boa_engine::JsResult<JsValue> {
    let title = args
        .first()
        .cloned()
        .unwrap_or_else(JsValue::undefined)
        .to_string(context)?
        .to_std_string_escaped();
    host_state(context).borrow_mut().set_title(title);
    Ok(JsValue::undefined())
}

#[cfg(test)]
mod tests {
    use super::{HostPage, JsRuntime};

    struct TestPage {
        title: String,
    }

    impl HostPage for TestPage {
        fn title(&self) -> String {
            self.title.clone()
        }

        fn set_title(&mut self, title: String) {
            self.title = title;
        }
    }

    fn runtime() -> JsRuntime {
        JsRuntime::new(Box::new(TestPage {
            title: "initial".to_string(),
        }))
    }

    #[test]
    fn arithmetic_eval() {
        let mut runtime = runtime();
        assert_eq!(runtime.eval("1 + 2 * 3").expect("eval"), "7");
    }

    #[test]
    fn console_capture() {
        let mut runtime = runtime();
        runtime
            .eval("console.log('hello', 42)")
            .expect("console.log runs");
        assert_eq!(runtime.take_logs(), vec!["hello 42".to_string()]);
        assert!(runtime.take_logs().is_empty());
    }

    #[test]
    fn host_title_round_trip() {
        let mut runtime = runtime();
        assert_eq!(
            runtime.eval("erbium.document.title").expect("getter"),
            "initial"
        );
        runtime
            .eval("erbium.document.title = 'changed'")
            .expect("setter");
        assert_eq!(runtime.page_title(), "changed");
        assert_eq!(
            runtime.eval("erbium.document.title").expect("getter again"),
            "changed"
        );
    }

    #[test]
    fn syntax_error_is_err() {
        let mut runtime = runtime();
        assert!(runtime.eval("let =").is_err());
    }

    #[test]
    fn runtime_error_is_err() {
        let mut runtime = runtime();
        assert!(runtime.eval("throw new Error('boom')").is_err());
    }
}
