# Native temporal values in the Rust evaluator

The evaluator, compiled collection paths, scopes, functions, selectors, and
writers pass `DwValue`. JSON is an external format and bridge representation.

`DwValue` distinguishes `Date`, `LocalDateTime`, `DateTime`, `LocalTime`, `Time`,
`TimeZone`, and `Period`. Calendar dates/times use parsed Chrono values; zoned
values carry a UTC offset and can retain an IANA time-zone identifier. Fractional precision is retained up to nine
digits in the Rust core. A period retains separate years/months and elapsed-time
components, so one calendar month is not approximated as a fixed number of days.

## Rust embedding

Use `execute_value` or a compiled script's `execute_value` /
`execute_value_with_context` methods for typed results. Supply typed variables
and attributes through `ExecutionContext::from_values`.
The `execute_value_to_writer` / `execute_value_to_writer_with_context` sink APIs
also accept native values without a JSON round trip.

The existing `execute_json`, `execute_json_with_context`, and compiled `execute`
adapters still accept and return `serde_json::Value`. Temporal results use ISO
strings by default, with formatted dates using the requested calendar pattern in JSON.
Code that previously
inspected the internal `__dwpy_temporal` / `__dwpy_period` objects should use the
native APIs and match on `DwValue` variants instead. `DwValue::Date` contains
a `DwDate` with a Chrono date and formatting metadata. Construct dates with
`DwValue::Date(naive_date.into())`. `DwValue::Number` retains
`serde_json::Number` rather than narrowing input numbers to `f64`.

## Host bridges and serialization

Ordinary JSON decoding never interprets marker-shaped user objects as dates.
`DwValue::from_transport_json` and `to_transport_json` are explicit adapters for
the Python bridge and WASM requests with `typed_transport=true`. Only these
adapters interpret or produce temporal tags. User dictionaries containing wire
keys are escaped in an object envelope and restored by the bridge.

Dates/times from the Python host, including variables and attributes, become
native scalars before evaluation. With `render_output=False`, Rust/WASM results
become Python `date`, `datetime`, or `time` values consistently. This also applies
to `now()`, temporal literals, and coercions that previously sometimes returned
strings. Use `.isoformat()` when consuming those unrendered values as text, or
select a rendered output format. Period results retain the existing ISO-string
representation at the Python boundary. Python's temporal types retain
microsecond precision; the Rust core and rendered text/JSON retain nanoseconds.

JSON, NDJSON, YAML, CSV, XML, and plain-text writers format native temporal scalars
without exposing tags. `output text`, `output plain`, and `output text/plain`
render the original date-arithmetic example as `2026-10-29`.

ISO-looking string values remain strings. Coerce them with `as Date`,
`as DateTime`, or the relevant temporal type before arithmetic. Type checks and
`typeOf` distinguish temporal scalars from strings and objects.

## Calendar formats and named time zones

```dataweave
%dw 2.0
output application/json
var date = "20000101" as Date {format: "yyyyMMdd"}
---
{
  datein: date,
  dateout: (now() >> "Europe/Stockholm") as Date as String {format: "yyyyMMdd"},
  iso: date as String
}
```

The Rust, WASM, and legacy Python evaluators now support common calendar date
patterns composed from year (`y`, `u`), month (`M`, `L`), day (`d`),
day of year (`D`), English weekday names and quoted literals. For numeric
calendar dates, parsing supports `SMART` (the default), `STRICT`, and
`LENIENT` modes. Use `uuuu` for strict parsing of a year without an era.
The JSON and text writers retain an explicitly requested Date format. Date
arithmetic, comparisons and explicit conversion to String operate on the
underlying calendar date. Locale-specific month/weekday parsing and uncommon
Java DateTimeFormatter tokens are limited.

The `>>` operator accepts IANA time zones, such as `Europe/Stockholm`, and
fixed UTC offsets such as `+05:30`. The Rust engine uses the compiled
`chrono-tz` database, also available in WASM. The Python interpreter uses
`zoneinfo` with the `tzdata` package as a fallback. Shifts preserve the
instant, account for daylight-saving transitions, and retain named-zone
information through subsequent period arithmetic and typed Python transport.

The regression examples in `tests/test_calendar_formats_and_timezones.py`
include the reported script, date resolution modes, invalid formats, and
deterministic DST transitions checked against the MuleSoft Playground
on 2026-12-18.
