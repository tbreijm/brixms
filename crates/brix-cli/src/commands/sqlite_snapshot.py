"""Read one typed SQLite snapshot for the Rust world sync command."""

import json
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
    return any(part in declared for part in ("CHAR", "CLOB", "TEXT"))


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
                source, expected = request["fields"][field]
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
                    source, expected = relations[relation]["fields"][field]
                    valid = (
                        (expected == "Str" and isinstance(value, str))
                        or (expected == "Int" and isinstance(value, int))
                        or (expected == "Bool" and isinstance(value, int) and value in (0, 1))
                    )
                    if not valid:
                        errors.append({
                            "code": "row-type", "relation": relation, "table": table,
                            "column": source, "field": field, "row": number,
                            "expected": expected, "actual": type(value).__name__,
                        })
                        if len(errors) == 25:
                            return {"errors": errors}
                    else:
                        converted[field] = bool(value) if expected == "Bool" else value
                if len(converted) == len(fields):
                    encoded = json.dumps(converted, separators=(",", ":"), ensure_ascii=True)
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
