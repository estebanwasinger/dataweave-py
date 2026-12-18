from __future__ import annotations

import atexit
import json
import os
import subprocess
import threading
from datetime import date, datetime, time
from pathlib import Path
from typing import Any, Callable, Dict, Optional
from zoneinfo import ZoneInfo

from . import parser
from ._python_runtime import DataWeaveEvaluationError
from ._rust_bridge import encode_bridge_value, json_default
from .formats import DWObject


_PACKAGE_ROOT = Path(__file__).resolve().parent.parent / "packages" / "dataweave-wasm"


class _WasmNodeBridge:
    _instance: Optional["_WasmNodeBridge"] = None
    _instance_lock = threading.Lock()

    def __init__(self) -> None:
        node = os.environ.get("DWPY_NODE", "node")
        package_root = Path(
            os.environ.get("DWPY_WASM_PACKAGE", str(_PACKAGE_ROOT))
        ).resolve()
        runner = package_root / "stdio.js"
        if not runner.is_file():
            raise RuntimeError(
                f"WASM bridge runner not found at {runner}; build the package first"
            )

        try:
            self.process = subprocess.Popen(
                [node, str(runner)],
                cwd=str(package_root),
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                bufsize=1,
            )
        except OSError as error:
            raise RuntimeError(f"Unable to start Node.js WASM bridge: {error}") from error

        self.lock = threading.Lock()

    @classmethod
    def instance(cls) -> "_WasmNodeBridge":
        with cls._instance_lock:
            if cls._instance is None:
                cls._instance = cls()
            return cls._instance

    def execute(
        self,
        request: Dict[str, Any],
        log_callback: Callable[[dict], None] | None = None,
    ) -> Any:
        encoded = json.dumps(request, separators=(",", ":"), allow_nan=False)
        with self.lock:
            if self.process.poll() is not None:
                raise RuntimeError("Node.js WASM bridge exited unexpectedly")
            assert self.process.stdin is not None
            assert self.process.stdout is not None
            self.process.stdin.write(encoded + "\n")
            self.process.stdin.flush()
            response_line = self.process.stdout.readline()

        if not response_line:
            raise RuntimeError("Node.js WASM bridge closed its output")
        response = json.loads(response_line)
        if log_callback is not None:
            for entry in response.get("logs", []):
                log_callback(entry)
            if response.get("logs_truncated"):
                log_callback({
                    "level": "warn",
                    "prefix": None,
                    "message": "Log capture limit reached; some messages were truncated or omitted.",
                })
        if not response.get("ok"):
            message = response.get("error", "WASM execution failed")
            if isinstance(message, str) and message.startswith("DataWeave parse error:"):
                parse_message = message.removeprefix("DataWeave parse error:").strip()
                if parse_message.startswith("Failed to parse input as "):
                    raise DataWeaveEvaluationError(parse_message)
                line, column = _parse_error_location(request)
                if line is not None and column is not None:
                    parse_message = f"{parse_message} (line: {line}, column: {column})"
                raise parser.ParseError(parse_message, line, column)
            raise DataWeaveEvaluationError(message)
        return _decode_wasm_value(response.get("result"))

    def close(self) -> None:
        process = self.process
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=1)
            except subprocess.TimeoutExpired:
                process.kill()


@atexit.register
def _close_wasm_bridge() -> None:
    bridge = _WasmNodeBridge._instance
    if bridge is not None:
        bridge.close()


class WasmDataWeaveRuntime:
    """DataWeave runtime backed by the Rust evaluator compiled to WASM."""

    def __init__(self, *, enable_module_imports: bool = True) -> None:
        self._enable_module_imports = enable_module_imports
        self._bridge = _WasmNodeBridge.instance()

    def execute(
        self,
        script_source: str,
        payload: Any,
        vars: Optional[Dict[str, Any]] = None,
        *,
        attributes: Any = None,
        properties: Optional[Dict[str, str]] = None,
        payload_format: Optional[str] = None,
        payload_format_options: Optional[Dict[str, Any]] = None,
        render_output: bool = True,
        output_mime_type: Optional[str] = None,
        log_callback: Callable[[dict], None] | None = None,
    ) -> Any:
        _validate_properties(properties)
        request: Dict[str, Any] = {
            "typed_transport": True,
            "script": script_source,
            "payload": _encode_wasm_value(payload),
            "vars": _encode_wasm_value(vars or {}),
            "attributes": _encode_wasm_value(attributes or {}),
            "properties": _encode_wasm_value(properties or {}),
            "render_output": render_output,
            "capture_logs": log_callback is not None,
        }
        if output_mime_type is not None:
            request["output_mime_type"] = output_mime_type
        if payload_format is not None:
            request["payload_format"] = payload_format
        if payload_format_options is not None:
            request["payload_format_options"] = _encode_wasm_value(
                payload_format_options
            )
        return self._bridge.execute(request, log_callback=log_callback)

    def capabilities(self) -> list[str]:
        return [
            "rust-core-evaluator",
            "wasm",
            "node-bridge",
        ]

    def last_execution_engine(self) -> str:
        return "rust-core"

    def infer_type_descriptor(
        self,
        script_source: str,
        payload: Any = None,
        vars: Optional[Dict[str, Any]] = None,
        attributes: Any = None,
        properties: Optional[Dict[str, str]] = None,
    ) -> Any:
        _validate_properties(properties)
        return self._bridge.execute(
            {
                "operation": "analyze",
                "typed_transport": True,
                "expression": script_source,
                "payload": _encode_wasm_value(payload),
                "vars": _encode_wasm_value(vars or {}),
                "attributes": _encode_wasm_value(attributes or {}),
                "properties": _encode_wasm_value(properties or {}),
            }
        )["inferredType"]

    def execute_smoke_json(self, script_source: str, payload_json: str) -> str:
        result = self.execute(
            script_source,
            payload_json,
            payload_format="application/json",
            render_output=False,
        )
        return json.dumps(result, default=json_default, separators=(",", ":"))


def _encode_wasm_value(value: Any) -> Any:
    encoded = json.dumps(encode_bridge_value(value), default=json_default, allow_nan=False)
    return json.loads(encoded)


def _decode_wasm_value(value: Any) -> Any:
    if isinstance(value, list):
        return [_decode_wasm_value(item) for item in value]
    if not isinstance(value, dict):
        return value

    if set(value) == {"__dwpy_object"}:
        return {key: _decode_wasm_value(item) for key, item in value["__dwpy_object"].items()}
    if set(value) == {"__dwpy_binary"}:
        return bytes(value["__dwpy_binary"])
    if set(value) == {"__dwpy_nonfinite"}:
        return {
            "nan": float("nan"),
            "inf": float("inf"),
            "-inf": float("-inf"),
        }[value["__dwpy_nonfinite"]]
    if "__dwpy_temporal" in value:
        kind = value["__dwpy_temporal"]
        raw = value["value"]
        if kind == "datetime":
            result = datetime.fromisoformat(raw.replace("Z", "+00:00"))
            if "timezone" in value:
                result = result.astimezone(ZoneInfo(value["timezone"]))
            return result
        if kind == "date":
            return date.fromisoformat(raw)
        if kind == "time":
            return time.fromisoformat(raw.replace("Z", "+00:00"))
    if "__dwpy_period" in value:
        return value.get("text", "")
    if set(value) == {"__dwpy_object_pairs"}:
        result = DWObject()
        for pair in value["__dwpy_object_pairs"]:
            result.add(pair["key"], _decode_wasm_value(pair.get("value")))
        return result
    return {key: _decode_wasm_value(item) for key, item in value.items()}


def _validate_properties(properties: Optional[Dict[str, str]]) -> None:
    """Reject invalid execution properties before crossing the WASM boundary."""
    if properties is None:
        return
    if not isinstance(properties, dict):
        raise ValueError("properties must be a JSON object with string values")
    for key, value in properties.items():
        if not isinstance(value, str):
            raise ValueError(f"property '{key}' must be a string value")


def _parse_error_location(request: Dict[str, Any]) -> tuple[Optional[int], Optional[int]]:
    source = request.get("script") or request.get("expression")
    if not isinstance(source, str):
        return None, None

    for line_number, line in enumerate(source.splitlines(), start=1):
        duplicate_comma = line.find(",,")
        if duplicate_comma >= 0:
            return line_number, duplicate_comma + 2

    return None, None
