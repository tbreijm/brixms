"""Read one typed SQLite snapshot for the Rust world sync command."""

import json
import math
from pathlib import Path
import sqlite3
from string import ascii_lowercase, ascii_uppercase
import sys


# SQLite folds ASCII letters only when resolving identifiers.
IDENTIFIER_FOLD = str.maketrans(ascii_uppercase, ascii_lowercase)


def quote_identifier(value):
    return '"' + value.replace('"', '""') + '"'


def column_accepts(declared, expected):
    declared = declared.upper()
    if expected == "Int":
        return "INT" in declared
    if expected == "Bool":
        return "INT" in declared or declared in ("BOOL", "BOOLEAN")
    if expected == "F64":
        return any(part in declared for part in ("REAL", "FLOA", "DOUB", "INT"))
    return any(part in declared for part in ("CHAR", "CLOB", "TEXT"))


def convert(value, expected, nullable):
    if value is None and nullable:
        return None
    if expected in ("Str", "Decimal") and isinstance(value, str):
        return value
    if expected == "Int" and isinstance(value, int):
        return value
    if expected == "Bool" and isinstance(value, int) and value in (0, 1):
        return bool(value)
    if expected == "F64" and isinstance(value, (int, float)):
        converted = float(value)
        if math.isfinite(converted) and converted == value:
            return repr(converted)
    if expected == "Structured" and isinstance(value, str):
        converted = json.loads(value)
        if isinstance(converted, (list, dict)):
            return value
    raise ValueError("unexpected SQLite storage class or field encoding")


def read_snapshot(database, relations):
    errors = []
    data = {}
    connection = sqlite3.connect(Path(database).absolute().as_uri() + "?mode=ro", uri=True)
    try:
        connection.execute("PRAGMA trusted_schema = OFF")
        connection.execute("BEGIN")
        reads = []
        for relation, request in relations.items():
            table = request["table"]
            match = connection.execute(
                "SELECT name FROM sqlite_schema WHERE name = ? COLLATE NOCASE "
                "AND type IN ('table', 'view')",
                (table,),
            ).fetchone()
            if match is None:
                errors.append({"code": "missing-table", "relation": relation, "table": table})
                continue
            columns = {
                name.translate(IDENTIFIER_FOLD): (name, declared)
                for name, declared in connection.execute(
                    "SELECT name, type FROM pragma_table_xinfo(?)", (match[0],)
                )
            }
            fields = list(request["fields"])
            field_sources = []
            for field in fields:
                source, expected, _ = request["fields"][field]
                column = columns.get(source.translate(IDENTIFIER_FOLD))
                if column is None:
                    errors.append({
                        "code": "missing-column", "relation": relation, "table": table,
                        "column": source, "field": field,
                    })
                    continue
                name, declared = column
                if not column_accepts(declared, expected):
                    errors.append({
                        "code": "column-type", "relation": relation, "table": table,
                        "column": source, "field": field, "expected": expected,
                        "actual": declared,
                    })
                field_sources.append("source_row." + quote_identifier(name))
            reads.append((relation, match[0], fields, field_sources))

        if errors:
            return {"errors": errors}

        bytes_read = 0
        for relation, table, fields, sources in reads:
            rows = []
            query = f"SELECT {', '.join(sources)} FROM {quote_identifier(table)} AS source_row"
            for number, row in enumerate(connection.execute(query), start=1):
                converted = {}
                for field, value in zip(fields, row):
                    source, expected, nullable = relations[relation]["fields"][field]
                    try:
                        converted[field] = convert(value, expected, nullable)
                    except (ValueError, OverflowError):
                        errors.append({
                            "code": "row-type", "relation": relation, "table": table,
                            "column": source, "field": field, "row": number,
                            "expected": expected, "actual": type(value).__name__,
                        })
                        if len(errors) == 25:
                            return {"errors": errors}
                if len(converted) == len(fields):
                    encoded = json.dumps(converted, separators=(",", ":"), ensure_ascii=True, allow_nan=False)
                    bytes_read += len(encoded) + 1
                    if bytes_read > 64 * 1024 * 1024:
                        return {"errors": [{"code": "snapshot-too-large", "limit_bytes": 64 * 1024 * 1024}]}
                    rows.append(converted)
            data[relation] = rows
        return {"errors": errors} if errors else {"rows": data}
    finally:
        connection.close()


if __name__ == "__main__":
    try:
        request = json.load(sys.stdin)
        result = read_snapshot(request["database"], request["relations"])
    except (sqlite3.Error, OSError, ValueError) as error:
        result = {"errors": [{"code": "sqlite-read", "message": str(error)}]}
    json.dump(result, sys.stdout, ensure_ascii=True, separators=(",", ":"))
