"""Compatibility cases checked against MuleSoft's Playground on 2026-12-18."""

import json
from datetime import date, datetime
from zoneinfo import ZoneInfo

import pytest

from dwpy.runtime import DataWeaveRuntime


@pytest.fixture(params=["auto", "python", "rust", "wasm"])
def runtime(request, monkeypatch):
    monkeypatch.delenv("DWPY_TEST_BACKEND", raising=False)
    monkeypatch.delenv("DWPY_BACKEND", raising=False)
    return DataWeaveRuntime(backend=request.param)


def evaluate_json(runtime, expression):
    return json.loads(runtime.execute(f"%dw 2.0\noutput application/json\n---\n{expression}", {}))


def test_reported_compact_date_and_stockholm_now(runtime):
    script = '''%dw 2.0
output application/json
var din = "20000101"
---
{
  datein: din as Date { format: "yyyyMMdd" },
  dateout: (now() >> "Europe/Stockholm") as Date as String { format: "yyyyMMdd" }
}'''
    stockholm = ZoneInfo("Europe/Stockholm")
    before = datetime.now(stockholm).strftime("%Y%m%d")
    result = json.loads(runtime.execute(script, {}))
    after = datetime.now(stockholm).strftime("%Y%m%d")
    assert result["datein"] == "20000101"
    assert result["dateout"] in {before, after}


@pytest.mark.parametrize("indent", ["", " indent=2"])
def test_date_format_is_preserved_by_the_writer_and_date_semantics(runtime, indent):
    script = f'''%dw 2.0
output application/json{indent}
var parsed = "20240229" as Date {{format: "yyyyMMdd"}}
---
{{
  parsed: parsed,
  iso: parsed as String,
  changed: parsed + |P1D|,
  recast: parsed as Date,
  format: parsed.^format,
  equal: parsed == |2024-02-29|,
  typed: parsed is Date,
  year: parsed.year,
  contained: [parsed] contains |2024-02-29|,
  nested: [parsed],
  written: write(parsed, "application/json")
}}'''
    assert json.loads(runtime.execute(script, {})) == {
        "parsed": "20240229",
        "iso": "2024-02-29",
        "changed": "2024-03-01",
        "recast": "2024-02-29",
        "format": "yyyyMMdd",
        "equal": True,
        "typed": True,
        "year": 2024,
        "contained": True,
        "nested": ["20240229"],
        "written": '"20240229"',
    }
    value = runtime.execute('"20240229" as Date {format: "yyyyMMdd"}', {}, render_output=False)
    assert isinstance(value, date)
    assert value == date(2024, 2, 29)


@pytest.mark.parametrize(
    "expression, expected",
    [
        ('"31-12-2024" as Date {format:"dd-MM-yyyy"}', "31-12-2024"),
        ('"31-Dec-99" as Date {format:"dd-MMM-yy"} as String', "2099-12-31"),
        ('"2024/2/9" as Date {format:"yyyy/M/d"}', "2024/2/9"),
        ('"20230229" as Date {format:"yyyyMMdd"}', "20230228"),
        ('"20230229" as Date {format:"yyyyMMdd", mode:"LENIENT"}', "20230301"),
        ('"20241301" as Date {format:"yyyyMMdd", mode:"LENIENT"}', "20250101"),
        ('"20240229" as Date {format:"uuuuMMdd", mode:"STRICT"}', "20240229"),
        ('|2024-02-29| as String {format:"d/M/y"}', "29/2/2024"),
        ('|2024-02-29| as String {format:"yyyy\' year \'MM\' month \'dd"}', "2024 year 02 month 29"),
        ('|2024-02-29| as String {format:"EEEE, MMMM d, yyyy"}', "Thursday, February 29, 2024"),
    ],
)
def test_calendar_patterns(runtime, expression, expected):
    assert evaluate_json(runtime, expression) == expected


@pytest.mark.parametrize(
    "expression",
    [
        '"2024-02-29" as Date {format:"yyyyMMdd"}',
        '"2024/2/9" as Date {format:"yyyy/MM/dd"}',
        '"20230229" as Date {format:"uuuuMMdd", mode:"STRICT"}',
        '"20240229" as Date {format:"yyyyMMdd", mode:"STRICT"}',
        '"20241301" as Date {format:"yyyyMMdd"}',
    ],
)
def test_invalid_date_is_a_coercion_error(runtime, expression):
    with pytest.raises(Exception, match=r"(?i)coerce.*Date"):
        evaluate_json(runtime, expression)


def test_timezone_shifts_use_real_dst_transitions(runtime):
    expression = '''{
      springBefore: |2024-03-31T00:59:59Z| >> "Europe/Stockholm",
      springAfter: |2024-03-31T01:00:00Z| >> "Europe/Stockholm",
      fallBefore: |2024-10-27T00:59:59Z| >> "Europe/Stockholm",
      fallAfter: |2024-10-27T01:00:00Z| >> "Europe/Stockholm",
      cet: |2024-07-01T22:30:00Z| >> "CET",
      kathmandu: |2024-01-01T00:00:00Z| >> "Asia/Kathmandu",
      ny: |2024-03-01T00:00:00Z| >> "America/New_York",
      fixed: |2024-01-01T00:00:00Z| >> |+05:30|,
      prefixed: |2024-01-01T00:00:00Z| >> "GMT+05:30",
      utc: |2024-01-01T01:00:00+01:00| >> "UTC",
      date: (|2024-01-01T23:30:00Z| >> "Europe/Stockholm") as Date as String {format:"yyyyMMdd"}
    }'''
    assert evaluate_json(runtime, expression) == {
        "springBefore": "2024-03-31T01:59:59+01:00",
        "springAfter": "2024-03-31T03:00:00+02:00",
        "fallBefore": "2024-10-27T02:59:59+02:00",
        "fallAfter": "2024-10-27T02:00:00+01:00",
        "cet": "2024-07-02T00:30:00+02:00",
        "kathmandu": "2024-01-01T05:45:00+05:45",
        "ny": "2024-02-29T19:00:00-05:00",
        "fixed": "2024-01-01T05:30:00+05:30",
        "prefixed": "2024-01-01T05:30:00+05:30",
        "utc": "2024-01-01T00:00:00Z",
        "date": "20240102",
    }


def test_timezone_shift_composes_with_calendar_and_duration_arithmetic(runtime):
    expression = '''{
      next: (|2024-03-30T12:00:00Z| >> "Europe/Stockholm") + |P1D|,
      hour: (|2024-03-31T00:30:00Z| >> "Europe/Stockholm") + |PT1H|,
      fromString: "2024-01-01T00:00:00Z" >> "Europe/Stockholm"
    }'''
    assert evaluate_json(runtime, expression) == {
        "next": "2024-03-31T13:00:00+02:00",
        "hour": "2024-03-31T03:30:00+02:00",
        "fromString": "2024-01-01T01:00:00+01:00",
    }
    shifted = runtime.execute(
        '|2024-03-30T12:00:00Z| >> "Europe/Stockholm"', {}, render_output=False
    )
    assert isinstance(shifted, datetime)
    assert runtime.execute('payload + |P1D|', shifted, render_output=False).isoformat() == (
        "2024-03-31T13:00:00+02:00"
    )


def test_nonexistent_timezone_reports_an_error(runtime):
    with pytest.raises(Exception, match=r"(?i)(timezone|shift operator)"):
        evaluate_json(runtime, '|2024-01-01T00:00:00Z| >> "Unknown/Zone"')


def test_shift_operators_preserve_array_and_comparison_semantics(runtime):
    result = evaluate_json(runtime, "[1 >> [2, 3], [1, 2] << 3, 3 > 2]")
    assert result == [[1, 2, 3], [1, 2, 3], True]
    assert runtime.execute("[[1]] as Array<Array<Number>>", {}) == [[1]]


def test_shift_composes_with_nested_multiline_expressions(runtime):
    expression = '''[|2024-01-01T23:30:00Z|] map ((value) ->
      (value /* shift before coercion */
        >> "Europe/Stockholm") as Date as String {format:"yyyyMMdd"}
    )'''
    assert evaluate_json(runtime, expression) == ["20240102"]


@pytest.mark.parametrize("backend", ["python", "rust", "wasm"])
def test_timezone_shift_infers_datetime(backend, monkeypatch):
    from dwpy.type_inference import infer_script_type
    from dwpy.typesystem import DATETIME

    monkeypatch.setenv("DWPY_TEST_BACKEND", backend)
    assert infer_script_type('|2024-01-01T00:00:00Z| >> "Europe/Stockholm"') == DATETIME
