"""Shared failure-log diagnostic extraction and bounded <=40-line digest formatting.

Used by both `tools/dev.py` (local check logs) and `tools/ci.py` (GitHub Actions failed job logs)
so compiler, test runner, linter, and linker failure patterns stay in one place.
"""
import re

DIGEST_MAX_LINES = 40
ANSI_RE = re.compile(r'\x1b\[[0-9;]*[A-Za-z]')
ISO_TS_RE = re.compile(r'^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\s*')

_LINKER_TOKENS = (
    'undefined reference to',
    'ld.lld: error:',
    'ld.lld.exe: error:',
    'error: linking with',
)


def strip_ansi(text):
    """Strip ANSI escape sequences and trailing CR from a single log line."""
    return ANSI_RE.sub('', text).rstrip('\r')


def extract_rust_line(lines, index):
    """Match a Rust/C/nextest/rustfmt/linker diagnostic at lines[index], or return None."""
    stripped = lines[index].strip()
    m_err = re.match(r'^error(?:\[([^\]]+)\])?:\s*(.+)$', stripped)
    if m_err and not m_err.group(2).startswith(('could not compile', 'aborting due to')):
        code = f'[{m_err.group(1)}]' if m_err.group(1) else ''
        msg = m_err.group(2)
        loc = None
        for j in range(index + 1, min(index + 4, len(lines))):
            m_loc = re.match(r'^\s*-->\s+((?:[A-Za-z]:)?.+?:\d+:\d+)\s*$', lines[j])
            if m_loc:
                loc = m_loc.group(1)
                break
        return f'{loc}: error{code}: {msg}' if loc else f'error{code}: {msg}'
    if re.match(r'^[^\s].*?\.(?:rs|c|cpp|h|hpp):\d+:\d+:\s*(?:error|warning)', stripped):
        return stripped
    if m_fmt := re.match(r'^Diff in (.+?) at line (\d+):', stripped):
        return f'{m_fmt.group(1)}:{m_fmt.group(2)}:1: rustfmt diff'
    if re.match(r'^(?:FAIL|TIMEOUT|LEAK)\s+\[[^\]]+\]\s+\S+', stripped):
        return stripped
    if m_test := re.match(r'^test\s+(\S+)\s+\.\.\.\s+FAILED$', stripped):
        return f'FAILED test {m_test.group(1)}'
    if m_panic := re.match(r"^thread '[^']+' panicked at ((?:[A-Za-z]:)?[^:]+:\d+:\d+):$", stripped):
        detail = lines[index + 1].strip() if index + 1 < len(lines) else ''
        return f'{m_panic.group(1)}: panicked: {detail}' if detail else f'{m_panic.group(1)}: panicked'
    if m_old_panic := re.match(r"^thread '[^']+' panicked at '(.+?)',\s*((?:[A-Za-z]:)?[^:]+:\d+:\d+)$", stripped):
        return f'{m_old_panic.group(2)}: panicked: {m_old_panic.group(1)}'
    if any(tok in stripped for tok in _LINKER_TOKENS):
        return stripped
    return None


def extract_gradle_line(lines, index):
    """Match a Java/Kotlin/Gradle/Android Lint diagnostic at lines[index], or return None."""
    stripped = lines[index].strip()
    if m := re.match(r'^(.+?\.java):(\d+):\s*error:\s*(.+)$', stripped):
        return f'{m.group(1)}:{m.group(2)}:1: error: {m.group(3)}'
    if m := re.match(r'^e:\s*(?:file:///)?(.+?\.kt):(\d+):(\d+)\s+(.+)$', stripped):
        return f'{m.group(1)}:{m.group(2)}:{m.group(3)}: error: {m.group(4)}'
    if m := re.match(r'^e:\s*(.+?\.kt):\s*\((\d+),\s*(\d+)\):\s*(.+)$', stripped):
        return f'{m.group(1)}:{m.group(2)}:{m.group(3)}: error: {m.group(4)}'
    if m := re.match(r'^(.+?):(\d+):\s*Error:\s*(.+)$', stripped):
        return f'{m.group(1)}:{m.group(2)}:1: lint error: {m.group(3)}'
    if re.match(r'^\S.*?>\s*\S.*?\s+FAILED$', stripped):
        return stripped
    if stripped == '* What went wrong:' and index + 1 < len(lines) and lines[index + 1].strip():
        return lines[index + 1].strip()
    return None


def extract_web_line(lines, index):
    """Match a Svelte/TypeScript/Node test/Vite diagnostic at lines[index], or return None."""
    stripped = lines[index].strip()
    if m := re.match(r'^([^\s].*?\.(?:svelte|ts|tsx|js|mjs)):(\d+):(\d+)\s+(Error|Warn):\s*(.+)$', stripped):
        return f'{m.group(1)}:{m.group(2)}:{m.group(3)}: {m.group(4)}: {m.group(5)}'
    if m := re.match(r'^([^\s].*?\.(?:svelte|ts|tsx|js|mjs)):(\d+):(\d+)$', stripped):
        if index + 1 < len(lines) and lines[index + 1].strip():
            return f'{m.group(1)}:{m.group(2)}:{m.group(3)}: {lines[index + 1].strip()}'
        return stripped
    if re.match(r'^(?:[✖✗]\s+|not ok \d+\s+-\s+)', stripped):
        return stripped
    if m := re.search(r'at .*?\(([^()]+\.(?:svelte|ts|tsx|js|mjs):\d+:\d+)\)', stripped):
        return f'{m.group(1)}: {stripped}'
    if stripped.startswith(('error during build:', '[vite]')) or re.match(r'^file:\s*\S+:\d+:\d+', stripped):
        return stripped
    return None


def extract_ci_diagnostics(lines, tail_fallback=8):
    """Extract high-signal diagnostics (or a clean log tail) from GitHub Actions job lines."""
    out = []
    exit_notes = []
    for i, raw in enumerate(lines):
        stripped = raw.strip()
        if not stripped or stripped.startswith(('##[group]', '##[endgroup]', '##[command]')):
            continue
        if stripped.startswith('##[error]'):
            msg = stripped[len('##[error]'):].strip()
            if msg.startswith('Process completed with exit code'):
                exit_notes.append(msg)
            elif msg:
                out.append(msg)
            continue
        hit = extract_rust_line(lines, i)
        if hit is not None:
            out.append(hit)
        elif re.match(r'^[^\s].*?\.(?:java|kt|svelte|ts|tsx|js|mjs):\d+:\d+:\s*(?:error|warning|Error)', stripped):
            out.append(stripped)
        elif (hit := extract_gradle_line(lines, i)) is not None:
            out.append(hit)
        elif re.match(r'^(?:FAIL|ERROR):\s+.+$', stripped):
            out.append(stripped)
        elif stripped.startswith(('AssertionError', 'RuntimeError:', 'SyntaxError:', 'ImportError:', 'error during build:')):
            out.append(stripped)
        elif re.match(r'^(?:[✖✗]\s+|not ok \d+\s+-\s+)', stripped):
            out.append(stripped)
    deduped = list(dict.fromkeys(out))
    if not deduped:
        tail = [
            line.strip()
            for line in lines
            if line.strip() and not line.strip().startswith(('##[group]', '##[endgroup]', '##[command]', '##[error]'))
        ]
        deduped = list(dict.fromkeys(tail[-tail_fallback:] if tail_fallback > 0 else []))
    if not deduped and exit_notes:
        deduped = list(dict.fromkeys(exit_notes))
    return deduped


def format_bounded_digest(blocks, max_lines=DIGEST_MAX_LINES, min_per_block=1, overflow_suffix='in logs'):
    """Format `(tag, header, extracted_lines)` blocks into at most `max_lines` lines."""
    if not blocks or max_lines <= 0:
        return []
    lines = []
    if len(blocks) == 1:
        _, header, extracted = blocks[0]
        lines.append(header)
        lines.extend(f'  {item}' for item in extracted)
    else:
        per_block = max(min_per_block, (max_lines - 1) // len(blocks) - 1)
        overflow = []
        for tag, header, extracted in blocks:
            lines.append(header)
            shown = extracted[:per_block]
            lines.extend(f'  {item}' for item in shown)
            overflow.extend(f'  [{tag}] {item}' for item in extracted[per_block:])
        lines.extend(overflow)
    if len(lines) > max_lines:
        omitted = len(lines) - (max_lines - 1)
        lines = lines[:max_lines - 1] + [f'... (+{omitted} more diagnostic lines{overflow_suffix})']
    return lines
