"""Render a terminal capture with SGR attributes (tmux capture-pane -e) as SVG.

usage: python3 -I scripts/ansi2svg.py <capture.txt> <out.svg> [title]

Used by scripts/screenshots. The font is CaskaydiaMono Nerd Font Mono when
installed (for poorgit's icons), else Menlo. Block elements and box-drawing
lines other than diagonals are drawn as shapes, since font glyphs leave gaps
at this line height; so are text decorations, which rsvg-convert drops from
positioned tspans.
"""

import dataclasses
import html
import re
import sys
import unicodedata

FONT = "CaskaydiaMono Nerd Font Mono, Menlo, monospace"
SIZE = 14
CELL_W = SIZE * 0.6
CELL_H = SIZE * 1.3
BASELINE = CELL_H * 0.78
UNDERLINE = BASELINE + SIZE * 0.14
STRIKE = BASELINE - SIZE * 0.28
OVERLINE = SIZE * 0.07
STROKE = SIZE * 0.07
PAD = 12
TITLE_H = 26
FG, BG = "#d4d4d4", "#1e1e1e"
BASIC = [
    "#1e1e1e", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5",
    "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#ffffff",
]
SINGLE, DOUBLE, CURLY, DOTTED, DASHED = 1, 2, 3, 4, 5
DASHES = {DOTTED: ' stroke-dasharray="1,2"', DASHED: ' stroke-dasharray="4,2"'}


def hex_colour(red, green, blue):
    return "#%02x%02x%02x" % tuple(min(value, 255) for value in (red, green, blue))


def xterm256(n):
    n = min(n, 255)
    if n < 16:
        return BASIC[n]
    if n < 232:
        n -= 16
        levels = [0, 95, 135, 175, 215, 255]
        return hex_colour(levels[n // 36], levels[n // 6 % 6], levels[n % 6])
    grey = 8 + (n - 232) * 10
    return hex_colour(grey, grey, grey)


@dataclasses.dataclass(frozen=True)
class Look:
    fg: str = None
    bg: str = None
    underline_colour: str = None
    bold: bool = False
    dim: bool = False
    italic: bool = False
    underline: int = 0
    strike: bool = False
    overline: bool = False
    reverse: bool = False
    hidden: bool = False


COLOUR_FIELDS = {38: "fg", 48: "bg", 58: "underline_colour"}
SWITCHES = {
    0: dataclasses.asdict(Look()),
    1: {"bold": True},
    2: {"dim": True},
    3: {"italic": True},
    4: {"underline": SINGLE},
    7: {"reverse": True},
    8: {"hidden": True},
    9: {"strike": True},
    21: {"underline": DOUBLE},
    22: {"bold": False, "dim": False},
    23: {"italic": False},
    24: {"underline": 0},
    27: {"reverse": False},
    28: {"hidden": False},
    29: {"strike": False},
    39: {"fg": None},
    49: {"bg": None},
    53: {"overline": True},
    55: {"overline": False},
    59: {"underline_colour": None},
    **{30 + n: {"fg": BASIC[n]} for n in range(8)},
    **{90 + n: {"fg": BASIC[n + 8]} for n in range(8)},
    **{40 + n: {"bg": BASIC[n]} for n in range(8)},
    **{100 + n: {"bg": BASIC[n + 8]} for n in range(8)},
}


def colour(values):
    """A 38/48/58 colour from the values after its code, and how many of them
    it spans."""
    if values[:1] == [5] and len(values) > 1:
        return xterm256(values[1]), 2
    if values[:1] == [2] and len(values) > 3:
        return hex_colour(*values[1:4]), 4
    if values[:1] in ([5], [2]):
        return None, len(values)
    return None, 0


def apply(look, params):
    state = dataclasses.asdict(look)
    fields = [field.split(":") for field in (params or "0").split(";")]
    i = 0
    while i < len(fields):
        code, *rest = fields[i]
        code = int(code or 0)
        if code in COLOUR_FIELDS:
            if rest:
                values = [int(part or 0) for part in rest]
                # The colon form may carry a colour-space id before r:g:b.
                if values[0] == 2 and len(values) > 4:
                    del values[1]
                state[COLOUR_FIELDS[code]], _ = colour(values)
            else:
                values = [int(field[0] or 0) for field in fields[i + 1:]]
                state[COLOUR_FIELDS[code]], spanned = colour(values)
                i += spanned
        # tmux writes its attribute codes of 10 and up as tens:units: 4:2 to
        # 4:5 are the underline styles and 5:3 is overline (53).
        elif code == 4 and rest:
            state["underline"] = int(rest[0] or 0)
        elif code == 5 and rest == ["3"]:
            state["overline"] = True
        else:
            state.update(SWITCHES.get(code, {}))
        i += 1
    return Look(**state)


ZERO_WIDTH_JOINER = "\u200d"
EMOJI_PRESENTATION = "\ufe0f"


def width(ch):
    # The soft hyphen is a format character that terminals still give a cell.
    if unicodedata.category(ch) in ("Mn", "Me", "Cf") and ch != "\xad":
        return 0
    return 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1


def parse(text):
    """Rows of (start column, end column, cells, look) runs, and each row's
    width in cells. A run's cells are [column, text] pairs, the text being one
    terminal cell's characters: a base and the marks or joined characters that
    tmux draws in its cell."""
    look = Look()
    rows = []
    token = re.compile(
        r"\x1b\[([0-9;:]*)m|\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b.|(.)", re.S
    )
    for line in text.split("\n"):
        runs, column, cells, start, previous = [], 0, [], 0, None
        for match in token.finditer(line):
            sgr, ch = match.groups()
            if sgr is not None:
                if cells:
                    runs.append((start, column, cells, look))
                    cells = []
                look = apply(look, sgr)
            elif ch is None or ch < " " or ch == "\x7f":
                continue
            elif previous and (not width(ch) or previous[1].endswith(ZERO_WIDTH_JOINER)):
                # Even across a style change, the mark belongs to the cell before it.
                if ch == EMOJI_PRESENTATION and cells and cells[-1] is previous \
                        and width(previous[1][0]) == 1:
                    column += 1
                previous[1] += ch
            else:
                if not cells:
                    start = column
                previous = [column, ch]
                cells.append(previous)
                column += width(ch)
        if cells:
            runs.append((start, column, cells, look))
        rows.append((runs, column))
    while rows and not rows[-1][0]:
        rows.pop()
    return rows


SHADES = {"░": 0.25, "▒": 0.5, "▓": 0.75}


def blocks():
    """Block elements as (x0, y0, x1, y1) rectangles in cell units."""
    table = {
        "▀": [(0, 0, 1, 0.5)],
        "▐": [(0.5, 0, 1, 1)],
        "▔": [(0, 0, 1, 1 / 8)],
        "▕": [(7 / 8, 0, 1, 1)],
        **{ch: [(0, 0, 1, 1)] for ch in SHADES},
    }
    for eighths in range(1, 9):
        table[chr(0x2580 + eighths)] = [(0, 1 - eighths / 8, 1, 1)]
        table[chr(0x2590 - eighths)] = [(0, 0, eighths / 8, 1)]
    quadrants = {"▘": "a", "▝": "b", "▖": "c", "▗": "d", "▚": "ad", "▞": "bc",
                 "▙": "acd", "▛": "abc", "▜": "abd", "▟": "bcd"}
    corners = {"a": (0, 0), "b": (0.5, 0), "c": (0, 0.5), "d": (0.5, 0.5)}
    for ch, parts in quadrants.items():
        table[ch] = [(x, y, x + 0.5, y + 0.5) for x, y in map(corners.get, parts)]
    return table


BLOCKS = blocks()
WEIGHTS = {"LIGHT": "light", "SINGLE": "light", "HEAVY": "heavy", "DOUBLE": "double"}
LINE_WIDTHS = {"light": STROKE * 1.2, "heavy": STROKE * 2.6, "double": STROKE}
# Half the distance between the two lines of a double arm.
GAP = STROKE * 1.6
DIRECTIONS = {"UP": "u", "DOWN": "d", "LEFT": "l", "RIGHT": "r", "HORIZONTAL": "lr", "VERTICAL": "ud"}
VECTORS = {"u": (0, -1), "d": (0, 1), "l": (-1, 0), "r": (1, 0)}
OPPOSITE = {"u": "d", "d": "u", "l": "r", "r": "l"}
SIDES = {"u": "lr", "d": "lr", "l": "ud", "r": "ud"}
DASH_COUNTS = {"DOUBLE": 2, "TRIPLE": 3, "QUADRUPLE": 4}


def box_drawings():
    """The box-drawing block's lines from their Unicode names, which spell out
    each arm and its weight ("DOWN SINGLE AND RIGHT DOUBLE"): arm weights by
    edge for straight lines and for arcs, and dashed lines as (weight, dash
    count, edge). Diagonals are left to the font."""
    arms, arcs, dashed = {}, {}, {}
    for code in range(0x2500, 0x2580):
        ch = chr(code)
        name = unicodedata.name(ch).removeprefix("BOX DRAWINGS ")
        words = name.split()
        if "DIAGONAL" in words:
            continue
        if "DASH" in words:
            weight, count, _, direction = words
            dashed[ch] = (WEIGHTS[weight], DASH_COUNTS[count], DIRECTIONS[direction][-1])
            continue
        # A segment without a weight takes the first one named: "DOUBLE UP AND HORIZONTAL".
        first = next(WEIGHTS[word] for word in words if word in WEIGHTS)
        edges = {}
        for segment in name.split(" AND "):
            segment_words = segment.split()
            weight = next((WEIGHTS[word] for word in segment_words if word in WEIGHTS), first)
            for word in segment_words:
                for edge in DIRECTIONS.get(word, ""):
                    edges[edge] = weight
        (arcs if "ARC" in words else arms)[ch] = edges
    return arms, arcs, dashed


ARMS, ARCS, DASH_LINES = box_drawings()


def arm_lines(arms, edge):
    """An arm's lines as (side, start) pairs: each line is shifted GAP towards
    `side` (None for a single line) and starts `start` from the centre towards
    the arm's edge. At a corner a line reaches the far side of the line it
    meets; at a junction it stops on it."""

    def offset(side):
        return GAP if arms.get(side) == "double" else 0

    def far_side(side):
        return offset(side) + LINE_WIDTHS[arms[side]] / 2

    through = OPPOSITE[edge] in arms
    if arms[edge] != "double":
        present = [side for side in SIDES[edge] if side in arms]
        if through or not present:
            return [(None, 0)]
        if len(present) == 2:
            return [(None, max(map(offset, present)))]
        return [(None, -far_side(present[0]))]
    lines = []
    for side in SIDES[edge]:
        other = OPPOSITE[side]
        if side in arms:
            start = offset(side) - LINE_WIDTHS[arms[side]] / 2
        elif through or other not in arms:
            start = 0
        else:
            start = -far_side(other)
        lines.append((side, start))
    return lines


def stroke_path(path, colour, width, extra=""):
    return f'<path d="{path}" stroke="{colour}" stroke-width="{width:.2f}" fill="none"{extra}/>'


def block(ch, x, y, fill):
    """SVG rectangles for a block element, or None."""
    if ch not in BLOCKS:
        return None
    return "".join(
        f'<rect x="{x + x0 * CELL_W:.2f}" y="{y + y0 * CELL_H:.2f}" '
        f'width="{(x1 - x0) * CELL_W:.2f}" height="{(y1 - y0) * CELL_H:.2f}" '
        f'fill="{fill}" fill-opacity="{SHADES.get(ch, 1)}" shape-rendering="crispEdges"/>'
        for x0, y0, x1, y1 in BLOCKS[ch]
    )


def box_lines(ch, x, y):
    """(weight, path data) pairs for a box-drawing character, or None."""
    if ch not in ARMS and ch not in ARCS and ch not in DASH_LINES:
        return None
    centre_x, centre_y = x + CELL_W / 2, y + CELL_H / 2

    def reach(edge):
        return CELL_W / 2 if edge in "lr" else CELL_H / 2

    def point(edge, distance, side=None):
        """The point `distance` from the centre towards `edge`, moved GAP towards `side`."""
        (dx, dy), (sx, sy) = VECTORS[edge], VECTORS.get(side, (0, 0))
        return f"{centre_x + dx * distance + sx * GAP:.2f},{centre_y + dy * distance + sy * GAP:.2f}"

    if ch in ARCS:
        start, end = (point(edge, reach(edge)) for edge in ARCS[ch])
        return [("light", f"M{start} Q{centre_x:.2f},{centre_y:.2f} {end}")]
    if ch in ARMS:
        return [
            (weight, f"M{point(edge, start, side)} L{point(edge, reach(edge), side)}")
            for edge, weight in ARMS[ch].items()
            for side, start in arm_lines(ARMS[ch], edge)
        ]
    weight, count, edge = DASH_LINES[ch]
    share = 2 * reach(edge) / count
    # Each dash fills 60% of its share of the cell, centred in it.
    return [
        (weight, f"M{point(edge, share * (index + 0.2) - reach(edge))} "
                 f"L{point(edge, share * (index + 0.8) - reach(edge))}")
        for index in range(count)
    ]


def decorations(look, x, y, length, fill):
    """Underline, strikethrough and overline lines across a run's cells."""
    underline_colour = look.underline_colour or fill
    out = []

    def straight(at, stroke, extra=""):
        out.append(f'<line x1="{x:.2f}" y1="{at:.2f}" x2="{x + length:.2f}" y2="{at:.2f}" '
                   f'stroke="{stroke}" stroke-width="{STROKE:.2f}"{extra}/>')

    under = y + UNDERLINE
    if look.underline == DOUBLE:
        straight(under - STROKE, underline_colour)
        straight(under + STROKE * 1.5, underline_colour)
    elif look.underline == CURLY:
        half = CELL_W / 2
        # `t` mirrors the previous control point, alternating the wave.
        waves = f"q{half / 2:.2f},{-STROKE * 1.5:.2f} {half:.2f},0" + f" t{half:.2f},0" * (
            round(length / half) - 1)
        out.append(stroke_path(f"M{x:.2f},{under:.2f} {waves}", underline_colour, STROKE))
    elif look.underline:
        straight(under, underline_colour, DASHES.get(look.underline, ""))
    if look.strike:
        straight(y + STRIKE, fill)
    if look.overline:
        straight(y + OVERLINE, fill)
    return out


def main():
    source, target = sys.argv[1], sys.argv[2]
    title = sys.argv[3] if len(sys.argv) > 3 else ""
    with open(source, encoding="utf-8") as handle:
        rows = parse(handle.read())
    columns = max((column for _, column in rows), default=80)
    top = PAD + (TITLE_H if title else 0)
    w = PAD * 2 + columns * CELL_W
    h = top + PAD + len(rows) * CELL_H
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{w:.0f}" height="{h:.0f}">',
        f'<rect width="100%" height="100%" rx="8" fill="{BG}"/>',
    ]
    if title:
        out.append(
            f'<text x="{PAD}" y="{PAD + 14}" font-family="{FONT}" font-size="13" '
            f'fill="#9a9a9a">{html.escape(title)}</text>'
        )
    # Box-drawing lines by (colour, weight, dim), each drawn as one path: a
    # stroke is filled as one shape, so joins between cells leave no
    # antialiased seam.
    lines = {}
    for index, (runs, _) in enumerate(rows):
        y = top + index * CELL_H
        for start, end, cells, look in runs:
            fg, bg = look.fg or FG, look.bg
            if look.reverse:
                fg, bg = bg or BG, fg
            x = PAD + start * CELL_W
            length = (end - start) * CELL_W
            if bg:
                out.append(
                    f'<rect x="{x:.2f}" y="{y:.2f}" width="{length:.2f}" '
                    f'height="{CELL_H:.2f}" fill="{bg}"/>'
                )
            if look.hidden:
                continue
            group = []
            # One positioned tspan per cell keeps the grid exact.
            spans = []
            for column, characters in cells:
                cell_x = PAD + column * CELL_W
                rectangles = block(characters, cell_x, y, fg)
                strokes = box_lines(characters, cell_x, y)
                if rectangles:
                    group.append(rectangles)
                elif strokes:
                    for weight, path in strokes:
                        lines.setdefault((fg, weight, look.dim), []).append(path)
                elif characters != " ":
                    spans.append((cell_x, characters))
            if spans:
                attrs = [f'fill="{fg}"']
                if look.bold:
                    attrs.append('font-weight="bold"')
                if look.italic:
                    attrs.append('font-style="italic"')
                group.append(
                    f'<text y="{y + BASELINE:.2f}" font-family="{FONT}" '
                    f'font-size="{SIZE}" {" ".join(attrs)}>'
                    + "".join(f'<tspan x="{span_x:.2f}">{html.escape(chars)}</tspan>'
                              for span_x, chars in spans)
                    + "</text>"
                )
            if length:
                group += decorations(look, x, y, length, fg)
            if look.dim and group:
                group = ['<g opacity="0.6">', *group, "</g>"]
            out += group
    for (colour, weight, dim), paths in lines.items():
        out.append(stroke_path("".join(paths), colour, LINE_WIDTHS[weight],
                               ' opacity="0.6"' if dim else ""))
    out.append("</svg>")
    with open(target, "w", encoding="utf-8") as handle:
        handle.write("\n".join(out))


if __name__ == "__main__":
    main()
