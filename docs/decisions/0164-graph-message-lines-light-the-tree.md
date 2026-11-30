# 0164 — Message lines light the tree edge; one curve per other pair

**Status:** accepted · 2026-11-30 (issue #265, umbrella #216)

**Amends:** [0089](0089-graph-message-lines.md) ("What is drawn": one line per directed pair, arrowhead at the recipient, the cap) and [0106](0106-graph-message-line-routing-and-hover.md) (orthogonal routing with square corners for every pair; hover by directed line). **Builds on:** [0073](0073-graph-view.md) (the band layout, the tree edges).

## Context

0089 and 0106 drew each direction of each pair as its own orthogonal line in lanes 6–15 units from the column gap's middle, where the grey tree elbows run. Most traffic is parent↔child, so most lines doubled a tree edge that was already there: two blue lines beside the grey trunk, crossing the other children's branches. The user reported it as hard to read once several agents talk, and chose "light up the tree".

## Decision

All in `core/message_lines.rs` (gpui-free); `app/graph_lines.rs` paints, `graph_view.rs` only adds the badges and the click hook.

- **A pair is one line.** `recent_pairs` aggregates by unordered pair `(a, b)`, `a < b`: the newest message (its sender, recipient, kind, time, fade step), the count in the window for **both** directions, and which ends received one (`to_a`, `to_b`). The cap (`MAX_LINES` = 24) now counts pairs. The 5-minute window and the three fade steps are unchanged.
- **Parent↔child: a lit edge, no route.** The pair colours its own branch of the tree edge in the accent: from where its trunk segment starts (the previous sibling's elbow; for the first child, whose edge is level, the parent's border) down to the elbow and into the child. The trunk above that is shared with earlier siblings and stays grey, so a pair lights only its own branch. Drawn 2 units wide over the 1.5-unit grey edge.
- **Every other pair: one curve.** It is routed through the free channels exactly as 0106 says (ports off a side's middle, lanes off the gap's middle, row gaps to pass a column), once per pair, then every corner is rounded into a cubic (up to 40 units). The cubic lies in the rectangle its two cut points span, and its level side is limited to the column gap the corner is in; a column gap is free of cards top to bottom, so the curve still never enters a card. An end piece may be rounded to its full length, so the curve leaves and enters a card level. Curves are flattened to short chords (6–20 per corner) for painting and hit tests, so what is tested is what is drawn.
- **Arrowheads** at each end that received a message in the window (⇄ when both did): into the child or the parent (up the trunk when the branch starts at a sibling's elbow) on a lit edge, level into the card on a curve. Both are computed with the route, and the pair's flags pick which to draw, so a new direction does not route again.
- **Count badge** on every line: a small accent pill with the count, near the child on a lit edge (a quarter of the column gap from its border), halfway along a curve. Gpui elements over the cards, scaled with the zoom, faded and dimmed with their line.
- **Hover** returns the pair (`Hover::Line { a, b }`) for a lit edge or a curve; the tooltip is about the newest message (`sender → recipient · kind · age`, plus `· N in 5 min` for the pair). A click selects the newest message's sender. Dimming the lines that do not touch a hovered card is unchanged.
- **Cost:** unchanged in kind. The route cache keys on the generation and the pair set; painting is one path per fade step per shape (lit, curve), one dimmed path per shape and one hovered path, so at most nine `paint_path` calls, plus at most 24 badge elements.

## Consequences

- 0089's "one line per directed pair" and "arrowhead at the recipient", and 0106's "orthogonal paths with square corners" and per-direction lanes, are replaced by the above. The rest of both stands (polling, which messages, routing channels, ports and lanes, hit tolerance, rings, legend).
- `gui_graph_open_ns` and the flood frame draw no messages; perf not measured (`PERF_CI` off).
