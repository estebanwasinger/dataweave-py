"""Calendar format parsing and time-zone resolution for the Python interpreter."""

from __future__ import annotations

from calendar import day_abbr, day_name, month_abbr, month_name, monthrange
from datetime import date, timedelta, timezone, tzinfo
import re
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError


def parse_calendar_date(text: str, pattern: str, mode: str = "SMART") -> date:
    """Parse common Java DateTimeFormatter calendar fields and quoted literals."""
    # Build the regular expression from the original tokens, preserving widths.
    tokens = re.finditer(r"''|'(?:[^']|'')*'|([a-zA-Z])\1*|.", pattern, re.DOTALL)
    fields = []
    expression = []
    mode = mode.upper()
    if mode not in {"SMART", "STRICT", "LENIENT"}:
        raise ValueError(f"Unknown date parsing mode '{mode}'")
    for match in tokens:
        token = match.group()
        char, count = token[0], len(token)
        if char == "'":
            if token == "'":
                raise ValueError(f"Unclosed literal in date format '{pattern}'")
            literal = "'" if token == "''" else token[1:-1].replace("''", "'")
            expression.append(re.escape(literal))
            continue
        if not char.isascii() or not char.isalpha():
            expression.append(re.escape(token))
            continue
        if char in "uy" and count in (1, 2, 4):
            if char == "y" and mode == "STRICT":
                raise ValueError("STRICT date parsing requires a proleptic year (u)")
            field = "year"
            regex = r"[0-9]{1,4}" if count == 1 else rf"[0-9]{{{count}}}"
        elif char in "ML" and count in (1, 2, 3, 4):
            field = "month"
            if count >= 3:
                names = month_abbr if count == 3 else month_name
                regex = "|".join(re.escape(name) for name in names if name)
            else:
                regex = r"[0-9]{1,2}" if count == 1 else r"[0-9]{2}"
        elif char == "d" and count in (1, 2):
            field = "day"
            regex = r"[0-9]{1,2}" if count == 1 else r"[0-9]{2}"
        elif char == "D" and count in (1, 3):
            field = "ordinal"
            regex = r"[0-9]{1,3}" if count == 1 else r"[0-9]{3}"
        elif (char == "E" and count <= 4) or (char in "ec" and count in (3, 4)):
            field = "weekday"
            names = day_name if count == 4 else day_abbr
            regex = "|".join(re.escape(name) for name in names)
        else:
            raise ValueError(f"Unsupported calendar format token '{token}'")
        fields.append((field, count))
        expression.append(f"({regex})")
    matched = re.fullmatch("".join(expression), text, flags=re.IGNORECASE)
    if matched is None:
        raise ValueError(f"Date '{text}' does not match format '{pattern}'")
    values = {}
    for (field, count), part in zip(fields, matched.groups()):
        if field == "month" and count >= 3:
            names = month_abbr if count == 3 else month_name
            value = next(index for index, name in enumerate(names) if name.casefold() == part.casefold())
        elif field == "weekday":
            names = day_name if count == 4 else day_abbr
            value = next(index for index, name in enumerate(names) if name.casefold() == part.casefold())
        else:
            value = int(part)
            if field == "year" and count == 2:
                value += 2000
        if field in values and values[field] != value:
            raise ValueError(f"Conflicting {field} in date '{text}'")
        values[field] = value
    if "year" not in values:
        raise ValueError(f"Date format '{pattern}' requires a year")
    year = values["year"]
    if "ordinal" in values:
        ordinal = values["ordinal"]
        result = date(year, 1, 1) + timedelta(days=ordinal - 1)
        if mode != "LENIENT" and (result.year != year or ordinal < 1):
            raise ValueError(f"Invalid day of year {ordinal}")
    else:
        if "month" not in values or "day" not in values:
            raise ValueError(f"Date format '{pattern}' requires a month and day")
        month, day = values["month"], values["day"]
        if mode == "LENIENT":
            year_offset, month_index = divmod(month - 1, 12)
            result = date(year + year_offset, month_index + 1, 1) + timedelta(days=day - 1)
        elif mode == "SMART" and 1 <= day <= 31:
            day = min(day, monthrange(year, month)[1])
            result = date(year, month, day)
        else:
            result = date(year, month, day)
    if "weekday" in values and result.weekday() != values["weekday"]:
        raise ValueError(f"Incorrect weekday in date '{text}'")
    return result


def resolve_timezone(zone: str | tzinfo) -> tzinfo:
    if isinstance(zone, tzinfo):
        return zone
    if zone in {"UTC", "GMT", "UT", "Z"}:
        return timezone.utc
    offset = re.fullmatch(r"(?:GMT|UTC|UT)?([+-])([0-9]{2}):([0-9]{2})", zone)
    if offset:
        sign, hour_text, minute_text = offset.groups()
        hours, minutes = int(hour_text), int(minute_text)
        if hours > 18 or minutes >= 60 or (hours == 18 and minutes):
            raise ValueError(f"Invalid timezone offset '{zone}'")
        delta = timedelta(hours=hours, minutes=minutes)
        return timezone(delta if sign == "+" else -delta)
    try:
        return ZoneInfo(zone)
    except (ZoneInfoNotFoundError, ValueError) as exc:
        raise ValueError(f"Unknown timezone '{zone}'") from exc
