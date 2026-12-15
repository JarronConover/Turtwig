"""JSONC text (settings.jsonc) for every script here: read it, and change one value with the comments and layout around it
kept. rust/app/src/jsonc_edit.rs does the same for the app."""
import json
import os
import re
import tempfile
from pathlib import Path


def jsonc_strip(text):
    """JSONC as plain JSON text: comments and trailing commas dropped, strings untouched."""
    out, i, n = [], 0, len(text)
    while i < n:
        c = text[i]
        if c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            out.append(text[i:j + 1])
            i = j + 1
        elif text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
        elif text.startswith("/*", i):
            e = text.find("*/", i + 2)
            i = n if e < 0 else e + 2
        else:
            out.append(c)
            i += 1
    return re.sub(r",(\s*[}\]])", r"\1", "".join(out))



def jsonc_load(text):
    return json.loads(jsonc_strip(text)) if text.strip() else {}



def _skip(text, i):
    n = len(text)
    while i < n:
        if text[i].isspace():
            i += 1
        elif text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
        elif text.startswith("/*", i):
            e = text.find("*/", i + 2)
            i = n if e < 0 else e + 2
        else:
            break
    return i



SCALAR_RE = re.compile(r"-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null")



def _value_end(text, i):
    """End index of the JSON(C) value starting at i."""
    n, depth = len(text), 0
    m = SCALAR_RE.match(text, i) if i < n and text[i] not in '"[{' else None
    if m:
        return m.end()  # a number or literal ends where it ends, not at the next comma or bracket
    while i < n:
        c = text[i]
        if c == '"':
            i += 1
            while i < n and text[i] != '"':
                i += 2 if text[i] == "\\" else 1
            i += 1
            if depth == 0:
                return i
            continue
        if text.startswith("//", i) or text.startswith("/*", i):
            i = _skip(text, i)
            continue
        if c in "[{":
            depth += 1
        elif c in "]}":
            depth -= 1
            if depth == 0:
                return i + 1
            if depth < 0:
                return i
        elif depth == 0 and c in ",":
            return i
        i += 1
    return n



def jsonc_top_spans(text):
    """{key: (value_start, value_end)} for the top-level object's keys, and the index after its `{`."""
    i = _skip(text, 0)
    if i >= len(text) or text[i] != "{":
        raise ValueError("settings file is not a JSON object")
    open_at, i, spans = i + 1, i + 1, {}
    while True:
        i = _skip(text, i)
        if i >= len(text) or text[i] == "}":
            return spans, open_at
        if text[i] == ",":
            i += 1
            continue
        k_end = _value_end(text, i)
        key = json.loads(text[i:k_end])
        i = _skip(text, k_end)
        i = _skip(text, i + 1)  # past ':'
        v_end = _value_end(text, i)
        spans[key] = (i, v_end)
        i = v_end



def indent_json(value, pad):
    return json.dumps(value, indent=2, ensure_ascii=False).replace("\n", "\n" + pad)



def _after_last_value(text, start, stop):
    """Where to add to a list or object body text[start:stop]: (index, needs_comma)."""
    i, last = start, None
    while True:
        i = _skip(text, i)
        if i >= stop:
            break
        if text[i] == ",":
            i += 1
            continue
        last = i = _value_end(text, i)
    if last is None:
        return start, False
    j = _skip(text, last)
    return (j + 1, False) if j < stop and text[j] == "," else (last, True)



def top_insert(text, key, value, raw=None):
    """Adds a top-level key as the object's first member."""
    spans, open_at = jsonc_top_spans(text)
    body = raw if raw is not None else indent_json(value, "  ")
    return text[:open_at] + f"\n  {json.dumps(key)}: {body}" + ("," if spans else "\n") + text[open_at:]



def jsonc_top_members(text):
    """{key: (key_start, value_end)} for the top-level object's members."""
    spans, _ = jsonc_top_spans(text)
    out = {}
    for key, (vs, ve) in spans.items():
        colon = text.rfind(":", 0, vs)
        ks = text.rfind(json.dumps(key), 0, colon)
        out[key] = (ks if ks >= 0 else vs, ve)
    return out



def array_elements(text, start, stop):
    """Spans of the elements of the array text[start:stop] (text[start] is its `[`)."""
    out, i = [], start + 1
    while True:
        i = _skip(text, i)
        if i >= stop - 1 or text[i] == "]":
            return out
        if text[i] == ",":
            i += 1
            continue
        j = _value_end(text, i)
        out.append((i, j))
        i = j



def object_members(text, start, stop):
    """{key: (key_start, value_start, value_end)} for the object text[start:stop] (text[start] is its `{`)."""
    out, i = {}, start + 1
    while True:
        i = _skip(text, i)
        if i >= stop - 1 or text[i] == "}":
            return out
        if text[i] == ",":
            i += 1
            continue
        k_end = _value_end(text, i)
        key = json.loads(text[i:k_end])
        v = _skip(text, _skip(text, k_end) + 1)
        v_end = _value_end(text, v)
        out[key] = (i, v, v_end)
        i = v_end



def value_span(text, path):
    """(start, end) of the value at a key path in a JSONC object, or None when a key on the way is missing."""
    s = _skip(text, 0)
    e = _value_end(text, s)
    for k in path:
        m = object_members(text, s, e).get(k) if text[s] == "{" else None
        if not m:
            return None
        s, e = m[1], m[2]
    return s, e



def member_span(text, path):
    """(key_start, value_end) of the member at a key path."""
    m = object_members(text, *value_span(text, path[:-1]))[path[-1]]
    return m[0], m[2]



def line_pad(text, i):
    """The indentation of the line holding text[i]."""
    ls = text.rfind("\n", 0, i) + 1
    return re.match(r"[ \t]*", text[ls:]).group(0)



def insert_member(text, obj, key, value):
    """Adds `"key": value` as the last member of the object spanning obj, indented like its members."""
    s, e = obj
    members = object_members(text, s, e)
    first = min((m[0] for m in members.values()), default=None)
    inline = first is None or "\n" not in text[s:first]
    pad = line_pad(text, s) + "  " if inline else line_pad(text, first)
    member = f"{json.dumps(key)}: {indent_json(value, pad)}"
    if not members:
        return text[:s + 1] + f"\n{pad}{member}\n{line_pad(text, s)}" + text[e - 1:]
    at = max(m[2] for m in members.values())
    j = _skip(text, at)
    at, comma = (j + 1, False) if text[j] == "," else (at, True)
    note = re.match(r"[ \t]*//[^\n]*", text[at:])  # a comment after the last member's value stays on its line
    eol = at + note.end() if note else at
    return text[:at] + ("," if comma else "") + text[at:eol] + f"\n{pad}{member}" + text[eol:]



def merge_leaves(text, path, value, only_unset, changes):
    """Merges an object into the one at `path`, rewriting only the values it sets: comments and every other key stay."""
    for k, v in value.items():
        p = [*path, k]
        obj = value_span(text, path)
        m = object_members(text, *obj).get(k)
        if m is None:
            text = insert_member(text, obj, k, v)
            changes.append({"kind": "leaf", "path": p, "had": False, "after": v})
            continue
        cur = jsonc_load(text[m[1]:m[2]])
        if isinstance(v, dict) and isinstance(cur, dict):
            text = merge_leaves(text, p, v, only_unset, changes)
        elif not only_unset and cur != v:
            text = text[:m[1]] + indent_json(v, line_pad(text, m[0])) + text[m[2]:]
            changes.append({"kind": "leaf", "path": p, "had": True, "before": cur, "after": v})
    return text



def remove_span(text, s, e):
    """Removes a list element or object member text[s:e] with one adjoining comma, and its line when it had one."""
    j = e
    while j < len(text) and text[j] in " \t":
        j += 1
    if j < len(text) and text[j] == ",":
        e = j + 1
    else:
        k = s - 1
        while k >= 0:
            if text[k] in " \t\r\n":
                k -= 1
                continue
            ls = text.rfind("\n", 0, k) + 1
            if text[ls:k + 1].lstrip().startswith("//"):  # a comment line heading the element goes with it
                k = ls - 1
                continue
            break
        if k >= 0 and text[k] == ",":
            s = k
    line_start = text.rfind("\n", 0, s) + 1
    if not text[line_start:s].strip():
        s = line_start
        nl = text.find("\n", e)
        if nl >= 0 and not text[e:nl].strip():
            e = nl + 1
    return text[:s] + text[e:]


def set_value(text, path, value):
    """`text` with the value at a key path set to `value`: replaced where it is, or added to the deepest object on the path."""
    if not text.strip():
        text = "{\n}\n"
    for n, key in enumerate(path):
        span, rest = value_span(text, path[:n + 1]), value
        for k in reversed(path[n + 1:]):
            rest = {k: rest}
        if span is None:
            return insert_member(text, value_span(text, path[:n]), key, rest)
        if n == len(path) - 1 or text[span[0]] != "{":
            return text[:span[0]] + indent_json(rest, line_pad(text, member_span(text, path[:n + 1])[0])) + text[span[1]:]
    raise ValueError("no key to set")


def remove_value(text, path):
    """`text` without the member at a key path."""
    if not text.strip() or value_span(text, path) is None:
        return text
    return remove_span(text, *member_span(text, path))


def write_settings(path, text):
    """Writes the file in one step, so the app never reads half of one. Through a link, keeping its permissions."""
    path = Path(os.path.realpath(path))
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w") as f:
            f.write(text)
        os.chmod(tmp, path.stat().st_mode & 0o777 if path.exists() else 0o644)
        os.replace(tmp, path)
    except BaseException:
        os.unlink(tmp)
        raise
