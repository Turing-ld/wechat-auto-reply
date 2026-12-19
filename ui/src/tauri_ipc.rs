use serde::de::DeserializeOwned;
use serde::Serialize;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = r#"
export async function tauri_invoke(cmd, args) {
  const api = globalThis.__TAURI__?.core?.invoke;
  if (!api) {
    throw new Error("未检测到 Tauri 运行环境（请在桌面应用窗口中运行）");
  }
  return await api(cmd, args);
}

export async function tauri_listen(eventName, callback) {
  const listen = globalThis.__TAURI__?.event?.listen;
  if (!listen) {
    return () => {};
  }
  return await listen(eventName, (event) => {
    callback(event.payload);
  });
}
"#)]
extern "C" {
    #[wasm_bindgen(catch)]
    async fn tauri_invoke(cmd: &str, args: JsValue) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(catch)]
    async fn tauri_listen(
        event_name: &str,
        callback: &Closure<dyn FnMut(JsValue)>,
    ) -> Result<JsValue, JsValue>;
}

pub async fn invoke<A: Serialize, R: DeserializeOwned>(
    cmd: &str,
    args: &A,
) -> Result<R, String> {
    let js_args = serde_wasm_bindgen::to_value(args).map_err(|e| format!("参数序列化失败: {e}"))?;
    let val = tauri_invoke(cmd, js_args)
        .await
        .map_err(|err| format_js_error(err))?;
    serde_wasm_bindgen::from_value(val).map_err(|e| format!("响应解析失败: {e}"))
}

pub async fn listen_json<T: DeserializeOwned + 'static>(
    event_name: &str,
    mut on_event: impl FnMut(T) + 'static,
) -> Result<(), String> {
    let closure = Closure::wrap(Box::new(move |payload: JsValue| {
        if let Ok(parsed) = serde_wasm_bindgen::from_value::<T>(payload) {
            on_event(parsed);
        }
    }) as Box<dyn FnMut(JsValue)>);

    let _unlisten = tauri_listen(event_name, &closure)
        .await
        .map_err(format_js_error)?;
    // Kept alive for the lifetime of the single-page root component.
    closure.forget();
    Ok(())
}

fn format_js_error(err: JsValue) -> String {
    if let Some(s) = err.as_string() {
        return s;
    }
    js_sys_fallback_string(&err)
}

#[wasm_bindgen(inline_js = r#"
export function js_error_to_string(err) {
  if (err && typeof err.message === "string") return err.message;
  try { return String(err); } catch { return "未知错误"; }
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = js_error_to_string)]
    fn js_sys_fallback_string(err: &JsValue) -> String;
}
