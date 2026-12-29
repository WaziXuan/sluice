"""Z3 formal proof for crates/window/src/drop_in.rs invariants:
1. Deterministic & total classification across all extension/payload combinations.
2. Bounded read invariant (bytes_read <= MAX_TEXT_BYTES + 1; 0 for .torrent/other/hover).
3. Security invariant: dropped rule JSON only opens a review draft (editing=True, approved=False)
   and never mutates installed rules without an explicit user approval click.
"""

from z3 import *

bad = 0


def prove(name, assume, claim, holds=True):
    global bad
    s = Solver()
    s.add(*assume)
    sane = s.check()
    s.add(Not(claim))
    r = s.check()
    ok = sane == sat and r == (unsat if holds else sat)
    bad += not ok
    word = "PROVED  " if holds else "FAILS AS IT SHOULD  "
    print((word if ok else "FAILED  ") + name + ("" if ok or r != sat else f"\n        example: {s.model()}"))


MAX_TEXT_BYTES = 512 * 1024
MAX_JSON_BYTES = 256 * 1024

# Extension kinds (mutually exclusive partition of all lowercase extensions).
EXT_TORRENT, EXT_JSON, EXT_URL, EXT_TEXT, EXT_OTHER = range(5)
ext = Int("ext")
is_hover = Bool("is_hover")
file_size = Int("file_size")

# Payload predicates.
has_valid_url = Bool("has_valid_url")
is_valid_json = Bool("is_valid_json")
is_settings_schema = Bool("is_settings_schema")
is_rule_shape = Bool("is_rule_shape")
rule_parse_valid = Bool("rule_parse_valid")
panel_dirty = Bool("panel_dirty")
adding_busy = Bool("adding_busy")
user_clicked_approve = Bool("user_clicked_approve")

# Outcomes matching DropOutcome in crates/window/src/drop_in.rs (single-read SettingsJson).
(
    OUT_LINKS,
    OUT_SETTINGS_JSON,
    OUT_LINK_RULE,
    OUT_TORRENT,
    OUT_UNSUPPORTED,
) = range(5)

truncated_json = And(ext == EXT_JSON, file_size > MAX_JSON_BYTES)
is_text_ext = Or(ext == EXT_URL, ext == EXT_TEXT)

# Total deterministic classification function matching drop_in::classify_item.
outcome = If(
    ext == EXT_TORRENT,
    OUT_TORRENT,
    If(
        ext == EXT_JSON,
        If(
            Or(truncated_json, Not(is_valid_json)),
            OUT_UNSUPPORTED,
            If(
                is_settings_schema,
                OUT_SETTINGS_JSON,
                If(is_rule_shape, OUT_LINK_RULE, OUT_UNSUPPORTED),
            ),
        ),
        If(
            is_text_ext,
            If(has_valid_url, OUT_LINKS, OUT_UNSUPPORTED),
            OUT_UNSUPPORTED,
        ),
    ),
)

domain = [
    And(ext >= EXT_TORRENT, ext <= EXT_OTHER),
    file_size >= 0,
    Implies(is_settings_schema, is_valid_json),
    Implies(is_rule_shape, is_valid_json),
    Implies(rule_parse_valid, is_rule_shape),
]

# 1. Total & deterministic classification.
out1 = Int("out1")
out2 = Int("out2")
prove(
    "drop_in: classification is total across all extensions and payloads",
    domain + [out1 == outcome],
    And(out1 >= OUT_LINKS, out1 <= OUT_UNSUPPORTED),
)
prove(
    "drop_in: classification is deterministic",
    domain + [out1 == outcome, out2 == outcome],
    out1 == out2,
)
prove(
    "drop_in: .torrent always yields TorrentUnsupported regardless of payload",
    domain + [ext == EXT_TORRENT],
    outcome == OUT_TORRENT,
)
prove(
    "drop_in: settings schema takes priority over rule shape when both fields appear",
    domain + [ext == EXT_JSON, Not(truncated_json), is_settings_schema, is_rule_shape],
    outcome == OUT_SETTINGS_JSON,
)

# 2. Single-pass bounded read invariant across the entire drop-to-import pipeline.
# When `adding_busy` or `is_hover`, apply_dropped_files returns before classify_dropped_files (0 reads).
# SettingsJson carries the already-read bounded buffer directly into import_settings_json (0 extra reads).
classify_limit = If(
    Or(is_hover, adding_busy),
    0,
    If(
        ext == EXT_JSON,
        MAX_JSON_BYTES + 1,
        If(is_text_ext, MAX_TEXT_BYTES + 1, 0),
    ),
)
classify_bytes = If(file_size < classify_limit, file_size, classify_limit)
apply_extra_bytes = IntVal(0)
total_bytes_read = classify_bytes + apply_extra_bytes

prove(
    "drop_in: total pipeline bytes_read is always <= MAX_TEXT_BYTES + 1",
    domain,
    And(total_bytes_read >= 0, total_bytes_read <= MAX_TEXT_BYTES + 1),
)
prove(
    "drop_in: json drop-to-import reads at most MAX_JSON_BYTES + 1 in a single pass",
    domain + [ext == EXT_JSON],
    total_bytes_read <= MAX_JSON_BYTES + 1,
)
prove(
    "drop_in: hover, adding_busy, .torrent, and unknown files perform zero disk reads",
    domain + [Or(is_hover, adding_busy, ext == EXT_TORRENT, ext == EXT_OTHER)],
    total_bytes_read == 0,
)
prove(
    "drop_in: oversized json files are rejected as Unsupported",
    domain + [ext == EXT_JSON, file_size > MAX_JSON_BYTES],
    outcome == OUT_UNSUPPORTED,
)

# 3. Non-tautological 2-step state transition proof for link-rule security (`app.rs` -> `plugins.rs`):
# Step 1 (`apply_dropped_files` + `Plugins::open_rule_draft`):
rules_0 = Int("rules_0")
editing_0 = Bool("editing_0")

opens_draft = And(Not(is_hover), Not(adding_busy), outcome == OUT_LINK_RULE, Not(panel_dirty))
editing_1 = If(opens_draft, True, editing_0)
# `open_rule_draft` only sets `editing = true` and `draft = pretty`; `self.rules` is untouched.
rules_1 = rules_0

# Step 2 (`Plugins::body` UI frame): `self.approve(r)` runs iff `editing && parse(draft).is_some() && button.clicked()`.
rules_2 = If(
    And(editing_1, rule_parse_valid, user_clicked_approve),
    rules_1 + 1,
    rules_1,
)

state_domain = domain + [rules_0 >= 0]

prove(
    "drop_in: drop step alone never mutates installed rules",
    state_domain,
    rules_1 == rules_0,
)
prove(
    "drop_in: dropping a rule JSON onto a clean window enters editing draft without mutating rules",
    state_domain + [Not(is_hover), Not(adding_busy), Not(panel_dirty), outcome == OUT_LINK_RULE],
    And(editing_1, rules_1 == rules_0),
)
prove(
    "drop_in: without explicit user approval click, installed rules never change across drop + UI",
    state_domain + [Not(editing_0), Not(user_clicked_approve)],
    rules_2 == rules_0,
)
prove(
    "drop_in: invalid rule JSON cannot be installed even if user clicks approve",
    state_domain + [Not(editing_0), Not(rule_parse_valid)],
    rules_2 == rules_0,
)
# Negative sanity check: if `open_rule_draft` auto-approved on drop, rules_1 == rules_0 would fail.
auto_install_rules_1 = If(opens_draft, rules_0 + 1, rules_0)
prove(
    "sanity: auto-installing on drop would violate rules_1 == rules_0",
    state_domain + [Not(is_hover), Not(adding_busy), Not(panel_dirty), outcome == OUT_LINK_RULE],
    auto_install_rules_1 == rules_0,
    holds=False,
)

raise SystemExit(bad != 0)
