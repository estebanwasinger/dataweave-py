use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyFloat, PyList, PyModule};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[pyclass]
struct RustDataWeaveRuntime {
    legacy_runtime: Option<Py<PyAny>>,
    allow_legacy_fallback: bool,
    last_engine: Mutex<String>,
}

#[pymethods]
impl RustDataWeaveRuntime {
    #[new]
    #[pyo3(signature = (*, enable_module_imports = true, allow_legacy_fallback = true))]
    fn new(
        py: Python<'_>,
        enable_module_imports: bool,
        allow_legacy_fallback: bool,
    ) -> PyResult<Self> {
        let legacy_runtime = if allow_legacy_fallback {
            let module = PyModule::import(py, "dwpy._python_runtime")?;
            let runtime_cls = module.getattr("DataWeaveRuntime")?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("enable_module_imports", enable_module_imports)?;
            Some(runtime_cls.call((), Some(&kwargs))?.unbind())
        } else {
            None
        };
        Ok(Self {
            legacy_runtime,
            allow_legacy_fallback,
            last_engine: Mutex::new("not-run".to_string()),
        })
    }

    #[pyo3(signature = (
        script_source,
        payload,
        vars = None,
        *,
        attributes = None,
        properties = None,
        payload_format = None,
        payload_format_options = None,
        render_output = true,
        output_mime_type = None,
        log_callback = None
    ))]
    fn execute(
        &self,
        py: Python<'_>,
        script_source: &str,
        payload: Py<PyAny>,
        vars: Option<Py<PyAny>>,
        attributes: Option<Py<PyAny>>,
        properties: Option<Py<PyAny>>,
        payload_format: Option<&str>,
        payload_format_options: Option<Py<PyAny>>,
        render_output: bool,
        output_mime_type: Option<&str>,
        log_callback: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if log_callback
            .as_ref()
            .is_some_and(|callback| !callback.bind(py).is_callable())
        {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "log_callback must be callable",
            ));
        }
        let attributes_json = attributes
            .as_ref()
            .map(|value| py_to_json(py, value.bind(py)))
            .transpose()?;
        let properties_json = properties
            .as_ref()
            .map(|value| py_to_json(py, value.bind(py)))
            .transpose()?;
        let properties_map = properties_json.map(properties_to_map).transpose()?;
        let payload_format_options_json = payload_format_options
            .as_ref()
            .map(|options| py_to_json(py, options.bind(py)))
            .transpose();
        let payload_format_options_json = match payload_format_options_json {
            Ok(value) => value,
            Err(err) => {
                return self.unsupported_or_legacy(
                    py,
                    script_source,
                    payload,
                    vars,
                    attributes,
                    properties,
                    payload_format,
                    payload_format_options,
                    render_output,
                    output_mime_type,
                    Some(err),
                );
            }
        };

        if is_supported_payload_request(payload_format, payload_format_options_json.as_ref())
            && (output_mime_type.is_some() || is_core_candidate(script_source))
        {
            if let Ok(payload_json) = py_to_json(py, payload.bind(py)) {
                let payload_json = match dwpy_core::parse_payload_format_with_options(
                    payload_json,
                    payload_format,
                    payload_format_options_json.as_ref(),
                ) {
                    Ok(value) if payload_format.is_some() => {
                        dwpy_core::DwValue::from(value).to_transport_json()
                    }
                    Ok(value) => value,
                    Err(err) => {
                        return self.unsupported_or_legacy(
                            py,
                            script_source,
                            payload,
                            vars,
                            attributes,
                            properties,
                            payload_format,
                            payload_format_options,
                            render_output,
                            output_mime_type,
                            Some(dataweave_evaluation_error(py, &err.to_string())?),
                        );
                    }
                };
                let vars_json = vars
                    .as_ref()
                    .map(|value| py_to_json(py, value.bind(py)))
                    .transpose();
                let entries = Arc::new(Mutex::new(Vec::new()));
                let mut loggers = dwpy_core::Loggers::default();
                if log_callback.is_some() {
                    let entries = entries.clone();
                    loggers.push(move |entry: &dwpy_core::LogEntry| {
                        entries.lock().unwrap().push(entry.clone());
                    });
                }
                let rust_result = vars_json.and_then(|vars_json| {
                    let (result, trace) = dwpy_core::with_execution_trace(script_source, || {
                        dwpy_core::execute_transport_with_output_mime_type(
                            script_source,
                            payload_json,
                            vars_json,
                            attributes_json.clone(),
                            properties_map.clone(),
                            None,
                            render_output,
                            loggers,
                            output_mime_type,
                        )
                    });
                    result.map_err(|err| rust_core_error(py, err, script_source, trace.as_deref()))
                });

                // A failed optimistic Rust attempt may be retried by the legacy
                // evaluator. Deliver only the attempt whose result is used.
                if rust_result.is_ok() || !self.allow_legacy_fallback {
                    if let Some(callback) = &log_callback {
                        let entries = std::mem::take(&mut *entries.lock().unwrap());
                        for entry in entries {
                            let value = serde_json::to_value(entry).map_err(|err| {
                                pyo3::exceptions::PyValueError::new_err(err.to_string())
                            })?;
                            callback.call1(py, (json_to_py_plain(py, value)?,))?;
                        }
                    }
                }

                match rust_result {
                    Ok(result) => {
                        self.set_last_engine("rust-core");
                        return json_to_py(py, result);
                    }
                    Err(err) => {
                        return self.unsupported_or_legacy(
                            py,
                            script_source,
                            payload,
                            vars,
                            attributes,
                            properties,
                            payload_format,
                            payload_format_options,
                            render_output,
                            output_mime_type,
                            Some(err),
                        );
                    }
                }
            }
        }

        self.unsupported_or_legacy(
            py,
            script_source,
            payload,
            vars,
            attributes,
            properties,
            payload_format,
            payload_format_options,
            render_output,
            output_mime_type,
            None,
        )
    }

    fn capabilities(&self) -> Vec<&'static str> {
        dwpy_core::engine_capabilities()
    }

    fn last_execution_engine(&self) -> String {
        self.last_engine
            .lock()
            .map(|value| value.clone())
            .unwrap_or_else(|_| "unknown".to_string())
    }

    fn execute_smoke_json(&self, script_source: &str, payload_json: &str) -> PyResult<String> {
        let payload = dwpy_core::parse_payload_format(
            serde_json::Value::String(payload_json.to_string()),
            Some("application/json"),
        )
        .map_err(|err| pyo3::exceptions::PyValueError::new_err(err.to_string()))?;
        let result = dwpy_core::execute_smoke(script_source, payload)
            .map_err(|err| pyo3::exceptions::PyNotImplementedError::new_err(err.to_string()))?;
        serde_json::to_string(&result)
            .map_err(|err| pyo3::exceptions::PyValueError::new_err(err.to_string()))
    }

    #[pyo3(signature = (script_source, payload = None, vars = None, *, attributes = None, properties = None))]
    fn infer_type_descriptor(
        &self,
        py: Python<'_>,
        script_source: &str,
        payload: Option<Py<PyAny>>,
        vars: Option<Py<PyAny>>,
        attributes: Option<Py<PyAny>>,
        properties: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let payload_json = payload
            .as_ref()
            .map(|value| py_to_json(py, value.bind(py)))
            .transpose()?;
        let vars_json = vars
            .as_ref()
            .map(|value| py_to_json(py, value.bind(py)))
            .transpose()?;
        let attributes_json = attributes
            .as_ref()
            .map(|value| py_to_json(py, value.bind(py)))
            .transpose()?;
        let _properties_json = properties
            .as_ref()
            .map(|value| py_to_json(py, value.bind(py)))
            .transpose()?
            .map(properties_to_map)
            .transpose()?;
        let decode = |value| {
            dwpy_core::DwValue::from_transport_json(value)
                .map_err(|err| pyo3::exceptions::PyValueError::new_err(err.to_string()))
        };
        let result = dwpy_core::infer_native_type_descriptor_with_context(
            script_source,
            payload_json.map(decode).transpose()?,
            vars_json.map(decode).transpose()?,
            attributes_json.map(decode).transpose()?,
        )
        .map_err(|err| pyo3::exceptions::PyNotImplementedError::new_err(err.to_string()))?;
        json_to_py(py, result.to_json())
    }
}

impl RustDataWeaveRuntime {
    fn set_last_engine(&self, value: &str) {
        if let Ok(mut last_engine) = self.last_engine.lock() {
            *last_engine = value.to_string();
        }
    }

    fn execute_legacy(
        &self,
        py: Python<'_>,
        script_source: &str,
        payload: Py<PyAny>,
        vars: Option<Py<PyAny>>,
        attributes: Option<Py<PyAny>>,
        properties: Option<Py<PyAny>>,
        payload_format: Option<&str>,
        payload_format_options: Option<Py<PyAny>>,
        render_output: bool,
        output_mime_type: Option<&str>,
    ) -> PyResult<Py<PyAny>> {
        let Some(legacy_runtime) = &self.legacy_runtime else {
            return Err(pyo3::exceptions::PyNotImplementedError::new_err(
                "Rust backend does not support this DataWeave feature and legacy fallback is disabled",
            ));
        };
        let kwargs = PyDict::new(py);
        if let Some(vars) = vars {
            kwargs.set_item("vars", vars)?;
        }
        if let Some(attributes) = attributes {
            kwargs.set_item("attributes", attributes)?;
        }
        if let Some(properties) = properties {
            kwargs.set_item("properties", properties)?;
        }
        if let Some(payload_format) = payload_format {
            kwargs.set_item("payload_format", payload_format)?;
        }
        if let Some(payload_format_options) = payload_format_options {
            kwargs.set_item("payload_format_options", payload_format_options)?;
        }
        kwargs.set_item("render_output", render_output)?;
        if let Some(mime) = output_mime_type {
            kwargs.set_item("output_mime_type", mime)?;
        }

        let result = legacy_runtime.bind(py).call_method(
            "execute",
            (script_source, payload),
            Some(&kwargs),
        )?;
        self.set_last_engine("python-legacy");
        Ok(result.unbind())
    }

    fn unsupported_or_legacy(
        &self,
        py: Python<'_>,
        script_source: &str,
        payload: Py<PyAny>,
        vars: Option<Py<PyAny>>,
        attributes: Option<Py<PyAny>>,
        properties: Option<Py<PyAny>>,
        payload_format: Option<&str>,
        payload_format_options: Option<Py<PyAny>>,
        render_output: bool,
        output_mime_type: Option<&str>,
        rust_error: Option<PyErr>,
    ) -> PyResult<Py<PyAny>> {
        if self.allow_legacy_fallback {
            return self.execute_legacy(
                py,
                script_source,
                payload,
                vars,
                attributes,
                properties,
                payload_format,
                payload_format_options,
                render_output,
                output_mime_type,
            );
        }
        self.set_last_engine("rust-unsupported");
        Err(rust_error.unwrap_or_else(|| {
            pyo3::exceptions::PyNotImplementedError::new_err(
                "Rust backend does not support this DataWeave feature and legacy fallback is disabled",
            )
        }))
    }
}

fn py_to_json(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<serde_json::Value> {
    let json = PyModule::import(py, "json")?;
    let bridge = PyModule::import(py, "dwpy._rust_bridge")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("default", bridge.getattr("json_default")?)?;
    let encoded: String = json
        .call_method(
            "dumps",
            (bridge.getattr("encode_bridge_value")?.call1((value,))?,),
            Some(&kwargs),
        )?
        .extract()?;
    serde_json::from_str(&encoded)
        .map_err(|err| pyo3::exceptions::PyValueError::new_err(err.to_string()))
}

fn properties_to_map(value: Value) -> PyResult<BTreeMap<String, String>> {
    let Value::Object(object) = value else {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "properties must be a JSON object with string values",
        ));
    };
    object
        .into_iter()
        .map(|(key, value)| {
            let Value::String(value) = value else {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "property '{key}' must be a string value",
                )));
            };
            Ok((key, value))
        })
        .collect()
}

fn json_to_py(py: Python<'_>, value: serde_json::Value) -> PyResult<Py<PyAny>> {
    if contains_special_marker(&value) {
        return json_to_py_preserving_dw_objects(py, value);
    }
    json_to_py_plain(py, value)
}

fn json_to_py_plain(py: Python<'_>, value: serde_json::Value) -> PyResult<Py<PyAny>> {
    let json = PyModule::import(py, "json")?;
    let encoded = serde_json::to_string(&value)
        .map_err(|err| pyo3::exceptions::PyValueError::new_err(err.to_string()))?;
    Ok(json.call_method1("loads", (encoded,))?.unbind())
}

fn contains_special_marker(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(contains_special_marker),
        serde_json::Value::Object(map) => {
            map.contains_key("__dwpy_object_pairs")
                || map.contains_key("__dwpy_binary")
                || map.contains_key("__dwpy_nonfinite")
                || map.contains_key("__dwpy_temporal")
                || map.contains_key("__dwpy_period")
                || map.contains_key("__dwpy_object")
                || map.values().any(contains_special_marker)
        }
        _ => false,
    }
}

fn json_to_py_preserving_dw_objects(
    py: Python<'_>,
    value: serde_json::Value,
) -> PyResult<Py<PyAny>> {
    match value {
        serde_json::Value::Array(items) => {
            let output = PyList::empty(py);
            for item in items {
                output.append(json_to_py_preserving_dw_objects(py, item)?)?;
            }
            Ok(output.unbind().into())
        }
        serde_json::Value::Object(mut map)
            if map.len() == 1 && map.contains_key("__dwpy_object") =>
        {
            let serde_json::Value::Object(values) = map.remove("__dwpy_object").unwrap() else {
                return Err(pyo3::exceptions::PyValueError::new_err(
                    "invalid escaped bridge object",
                ));
            };
            let output = PyDict::new(py);
            for (key, value) in values {
                output.set_item(key, json_to_py_preserving_dw_objects(py, value)?)?;
            }
            Ok(output.unbind().into())
        }
        serde_json::Value::Object(map)
            if map.len() == 1 && map.contains_key("__dwpy_object_pairs") =>
        {
            let formats = PyModule::import(py, "dwpy.formats")?;
            let object = formats.getattr("DWObject")?.call0()?;
            let pairs = map
                .get("__dwpy_object_pairs")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err("invalid DWObject pair marker")
                })?;
            for pair in pairs {
                let pair = pair.as_object().ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err("invalid DWObject pair entry")
                })?;
                let key = pair
                    .get("key")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        pyo3::exceptions::PyValueError::new_err("invalid DWObject pair key")
                    })?;
                let value = pair
                    .get("value")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                object.call_method1("add", (key, json_to_py_preserving_dw_objects(py, value)?))?;
            }
            Ok(object.unbind())
        }
        serde_json::Value::Object(map) if map.len() == 1 && map.contains_key("__dwpy_binary") => {
            let bytes = map
                .get("__dwpy_binary")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| pyo3::exceptions::PyValueError::new_err("invalid binary marker"))?
                .iter()
                .map(|item| {
                    let byte = item.as_u64().ok_or_else(|| {
                        pyo3::exceptions::PyValueError::new_err("invalid binary byte")
                    })?;
                    if byte > 255 {
                        return Err(pyo3::exceptions::PyValueError::new_err(
                            "invalid binary byte",
                        ));
                    }
                    Ok(byte as u8)
                })
                .collect::<PyResult<Vec<_>>>()?;
            Ok(PyBytes::new(py, &bytes).unbind().into())
        }
        serde_json::Value::Object(map)
            if map.len() == 1 && map.contains_key("__dwpy_nonfinite") =>
        {
            let value = map
                .get("__dwpy_nonfinite")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err("invalid nonfinite marker")
                })?;
            let value = match value {
                "nan" => f64::NAN,
                "inf" => f64::INFINITY,
                "-inf" => f64::NEG_INFINITY,
                _ => {
                    return Err(pyo3::exceptions::PyValueError::new_err(
                        "invalid nonfinite value",
                    ))
                }
            };
            Ok(PyFloat::new(py, value).unbind().into())
        }
        serde_json::Value::Object(map) if map.contains_key("__dwpy_temporal") => {
            let kind = map
                .get("__dwpy_temporal")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err("invalid temporal marker")
                })?;
            let value = map
                .get("value")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| pyo3::exceptions::PyValueError::new_err("invalid temporal value"))?;
            let datetime = PyModule::import(py, "datetime")?;
            let object = match kind {
                "datetime" => {
                    let value = datetime.getattr("datetime")?
                        .call_method1("fromisoformat", (value.replace('Z', "+00:00"),))?;
                    if let Some(zone) = map.get("timezone").and_then(serde_json::Value::as_str) {
                        let zone = PyModule::import(py, "zoneinfo")?.getattr("ZoneInfo")?.call1((zone,))?;
                        value.call_method1("astimezone", (zone,))?
                    } else {
                        value
                    }
                }
                "date" => datetime
                    .getattr("date")?
                    .call_method1("fromisoformat", (value,))?,
                "time" => datetime
                    .getattr("time")?
                    .call_method1("fromisoformat", (value.replace('Z', "+00:00"),))?,
                _ => {
                    return Err(pyo3::exceptions::PyValueError::new_err(
                        "invalid temporal kind",
                    ))
                }
            };
            Ok(object.unbind())
        }
        serde_json::Value::Object(map) if map.contains_key("__dwpy_period") => {
            let value = map
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            Ok(value.into_pyobject(py)?.unbind().into())
        }
        serde_json::Value::Object(map) => {
            let output = PyDict::new(py);
            for (key, value) in map {
                output.set_item(key, json_to_py_preserving_dw_objects(py, value)?)?;
            }
            Ok(output.unbind().into())
        }
        other => json_to_py_plain(py, other),
    }
}

fn dataweave_evaluation_error(py: Python<'_>, message: &str) -> PyResult<PyErr> {
    let module = PyModule::import(py, "dwpy._python_runtime")?;
    let error_cls = module.getattr("DataWeaveEvaluationError")?;
    Ok(PyErr::from_value(error_cls.call1((message,))?))
}

fn rust_core_error(
    py: Python<'_>,
    err: dwpy_core::DwError,
    script_source: &str,
    trace: Option<&str>,
) -> PyErr {
    let raw_message = dwpy_core::execution_error_message(&err);
    if raw_message.starts_with("DataWeave parse error:") {
        let message = match trace {
            Some(trace) => format!("{raw_message}{trace}"),
            None => parse_error_message(&raw_message, script_source),
        };
        return dataweave_parse_error(py, &message)
            .unwrap_or_else(|_| pyo3::exceptions::PyValueError::new_err(raw_message));
    }
    let mut message = rust_core_error_message(&raw_message, script_source);
    if let Some(trace) = trace {
        message.push_str(trace);
    }
    dataweave_evaluation_error(py, &message)
        .unwrap_or_else(|_| pyo3::exceptions::PyNotImplementedError::new_err(message))
}

fn rust_core_error_message(message: &str, _script_source: &str) -> String {
    message.to_string()
}

fn dataweave_parse_error(py: Python<'_>, message: &str) -> PyResult<PyErr> {
    let module = PyModule::import(py, "dwpy.parser")?;
    let error_cls = module.getattr("ParseError")?;
    Ok(PyErr::from_value(error_cls.call1((message,))?))
}

fn parse_error_message(message: &str, script_source: &str) -> String {
    let (line, column) = script_source
        .find(",,")
        .map(|index| line_column(script_source, index + 1))
        .unwrap_or_else(|| line_column(script_source, script_source.len()));
    format!("{message} (line: {line}, column: {column})")
}

fn line_column(source: &str, byte_index: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut column = 1usize;
    for (index, ch) in source.char_indices() {
        if index >= byte_index {
            break;
        }
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

fn is_core_candidate(script_source: &str) -> bool {
    let header_source = dwpy_core::parse_script_boundary_span(script_source)
        .map(|(delimiter_start, _)| &script_source[..delimiter_start])
        .unwrap_or(script_source);
    let output_line = header_source
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("output ").map(str::trim));

    let output = output_line.and_then(|line| line.split_whitespace().next());

    match output {
        None | Some("application/python") => true,
        Some(value)
            if value == "json" || value == "application/json" || value.ends_with("+json") =>
        {
            let Some(line) = output_line else {
                return false;
            };
            is_supported_json_output_line(line)
        }
        Some("application/csv") => {
            let Some(line) = output_line else {
                return false;
            };
            is_supported_csv_output_line(line)
        }
        Some("ndjson") | Some("application/x-ndjson") | Some("application/x-ldjson") => {
            let Some(line) = output_line else {
                return false;
            };
            is_supported_ndjson_output_line(line)
        }
        Some("application/xml") => {
            let Some(line) = output_line else {
                return false;
            };
            is_supported_xml_output_line(line)
        }
        Some("yaml")
        | Some("yml")
        | Some("application/yaml")
        | Some("application/x-yaml")
        | Some("text/yaml")
        | Some("text/x-yaml") => {
            let Some(line) = output_line else {
                return false;
            };
            is_supported_yaml_output_line(line)
        }
        Some("text/plain") | Some("plain") | Some("text") => true,
        Some("markdown") | Some("md") | Some("text/markdown") | Some("text/x-markdown") => {
            let Some(line) = output_line else {
                return false;
            };
            is_supported_markdown_output_line(line)
        }
        _ => false,
    }
}

fn is_supported_payload_request(
    payload_format: Option<&str>,
    payload_format_options: Option<&serde_json::Value>,
) -> bool {
    if !is_supported_payload_options(payload_format, payload_format_options) {
        return false;
    }
    match payload_format {
        None => true,
        Some("csv") | Some("application/csv") | Some("text/csv") => true,
        value => matches!(
            value,
            Some("json")
                | Some("application/json")
                | Some("ndjson")
                | Some("application/x-ndjson")
                | Some("application/x-ldjson")
                | Some("xml")
                | Some("application/xml")
                | Some("text/xml")
                | Some("yaml")
                | Some("yml")
                | Some("application/yaml")
                | Some("application/x-yaml")
                | Some("text/yaml")
                | Some("text/x-yaml")
                | Some("csv")
                | Some("application/csv")
                | Some("text/csv")
                | Some("markdown")
                | Some("md")
                | Some("text/markdown")
                | Some("text/x-markdown")
        ),
    }
}

fn is_supported_payload_options(
    payload_format: Option<&str>,
    payload_format_options: Option<&serde_json::Value>,
) -> bool {
    let Some(options) = payload_format_options else {
        return true;
    };
    let Some(map) = options.as_object() else {
        return false;
    };
    match payload_format {
        Some("csv") | Some("application/csv") | Some("text/csv") => map.keys().all(|key| {
            matches!(
                key.as_str(),
                "separator"
                    | "quote"
                    | "escape"
                    | "header"
                    | "ignoreEmptyLine"
                    | "bodyStartLineNumber"
                    | "headerLineNumber"
                    | "streaming"
            )
        }),
        Some("markdown") | Some("md") | Some("text/markdown") | Some("text/x-markdown") => {
            map.keys().all(|key| key == "header")
        }
        Some("ndjson") | Some("application/x-ndjson") | Some("application/x-ldjson") => map
            .keys()
            .all(|key| matches!(key.as_str(), "ignoreEmptyLine" | "skipInvalid")),
        _ => map.is_empty(),
    }
}

fn is_supported_json_output_line(line: &str) -> bool {
    let mut tokens = line.split_whitespace();
    let Some(mime) = tokens.next() else {
        return false;
    };
    if !(mime == "json" || mime == "application/json" || mime.ends_with("+json")) {
        return false;
    }
    let mut tokens = tokens.collect::<Vec<_>>();
    if tokens.first() == Some(&"with") && matches!(tokens.get(1), Some(&"json" | &"binary")) {
        tokens.drain(..2);
    }
    parse_output_option_tokens(tokens)
        .is_some_and(|options| options.into_iter().all(is_supported_json_output_option))
}

fn parse_output_option_tokens(tokens: Vec<&str>) -> Option<Vec<(&str, &str)>> {
    let mut options = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        let token = tokens[index];
        if let Some((key, value)) = token.split_once('=') {
            if value.is_empty() {
                let value = *tokens.get(index + 1)?;
                options.push((key, value));
                index += 2;
            } else {
                options.push((key, value));
                index += 1;
            }
            continue;
        }
        if tokens.get(index + 1) == Some(&"=") {
            let value = *tokens.get(index + 2)?;
            options.push((token, value));
            index += 3;
            continue;
        }
        return None;
    }
    Some(options)
}

fn is_supported_json_output_option((key, value): (&str, &str)) -> bool {
    let value = value.trim_matches('"');
    if key == "indent" && (value == "false" || value.parse::<usize>().is_ok()) {
        return true;
    }
    matches!(key, "ensure_ascii" | "sort_keys" | "duplicateKeyAsArray")
        && matches!(value, "true" | "false" | "True" | "False")
}

fn is_supported_csv_output_line(line: &str) -> bool {
    let mut chars = line.chars().peekable();
    let mut tokens = Vec::new();
    while chars.peek().is_some() {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut token = String::new();
        let mut quoted = false;
        let mut escaped = false;
        while let Some(&ch) = chars.peek() {
            if !quoted && ch.is_whitespace() {
                break;
            }
            chars.next();
            token.push(ch);
            if ch == '"' && !escaped {
                quoted = !quoted;
            }
            if ch == '\\' && !escaped {
                escaped = true;
            } else {
                escaped = false;
            }
        }
        if !token.is_empty() {
            tokens.push(token);
        }
    }
    if tokens.first().map(String::as_str) != Some("application/csv") {
        return false;
    }
    tokens.iter().skip(1).all(|token| {
        token.split_once('=').is_some_and(|(key, _)| {
            matches!(
                key,
                "separator"
                    | "quote"
                    | "escape"
                    | "header"
                    | "columns"
                    | "quoteValues"
                    | "quoteHeader"
                    | "lineSeparator"
                    | "newline"
                    | "bufferSize"
                    | "deferred"
                    | "encoding"
                    | "bodyStartLineNumber"
                    | "headerLineNumber"
                    | "ignoreEmptyLine"
            )
        })
    })
}

fn is_supported_ndjson_output_line(line: &str) -> bool {
    let mut tokens = line.split_whitespace();
    if !matches!(
        tokens.next(),
        Some("ndjson" | "application/x-ndjson" | "application/x-ldjson")
    ) {
        return false;
    }
    parse_output_option_tokens(tokens.collect()).is_some_and(|options| {
        options.into_iter().all(|(key, _)| {
            matches!(
                key,
                "skipNullOn"
                    | "writeAttributes"
                    | "bufferSize"
                    | "deferred"
                    | "encoding"
                    | "ensure_ascii"
            )
        })
    })
}

fn is_supported_xml_output_line(line: &str) -> bool {
    let mut tokens = line.split_whitespace();
    if tokens.next() != Some("application/xml") {
        return false;
    }
    for token in tokens {
        if token.starts_with("root=") || token.starts_with("inlineCloseOn=") {
            continue;
        }
        return false;
    }
    true
}

fn is_supported_yaml_output_line(line: &str) -> bool {
    let mut tokens = line.split_whitespace();
    matches!(
        tokens.next(),
        Some(
            "yaml"
                | "yml"
                | "application/yaml"
                | "application/x-yaml"
                | "text/yaml"
                | "text/x-yaml"
        )
    ) && tokens
        .all(|token| token.starts_with("skipNullOn=") || token.starts_with("writeDeclaration="))
}

fn is_supported_markdown_output_line(line: &str) -> bool {
    let mut tokens = line.split_whitespace();
    if !matches!(
        tokens.next(),
        Some("markdown" | "md" | "text/markdown" | "text/x-markdown")
    ) {
        return false;
    }
    tokens.all(|token| token.starts_with("header=") || token.starts_with("columns="))
}

#[pyfunction]
fn function_catalog_json() -> PyResult<String> {
    serde_json::to_string(dwpy_core::function_catalog::functions())
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}
#[pyfunction]
#[pyo3(signature = (script, line, column, module_sources_json = None))]
fn complete_symbols_json(
    script: &str,
    line: usize,
    column: usize,
    module_sources_json: Option<&str>,
) -> PyResult<String> {
    let modules = module_sources_json
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?
        .unwrap_or_default();
    serde_json::to_string(&dwpy_core::completion::complete_with_modules(
        script, line, column, &modules,
    ))
    .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}
#[pyfunction]
fn complete_fields_json(
    script: &str,
    line: usize,
    column: usize,
    context_json: &str,
) -> PyResult<String> {
    let context: serde_json::Value = serde_json::from_str(context_json)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    let items = dwpy_core::completion::complete_fields(script, line, column, |root| {
        context.get(root).cloned().map(dwpy_core::DwValue::from)
    });
    serde_json::to_string(&items)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}
#[pyfunction]
fn module_signatures_json(source: &str) -> PyResult<String> {
    serde_json::to_string(&dwpy_core::language::module_signatures(source))
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}

#[pymodule]
fn _dwpy_rust(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<RustDataWeaveRuntime>()?;
    module.add_function(wrap_pyfunction!(function_catalog_json, module)?)?;
    module.add_function(wrap_pyfunction!(complete_symbols_json, module)?)?;
    module.add_function(wrap_pyfunction!(complete_fields_json, module)?)?;
    module.add_function(wrap_pyfunction!(module_signatures_json, module)?)?;
    Ok(())
}
