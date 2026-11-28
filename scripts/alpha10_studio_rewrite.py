"""Optional-join rewrite of the pinned 3a9ff30 public Studio fixture only."""

import re


def replace_once(source, pattern, replacement):
    result, count = re.subn(pattern, lambda _: replacement, source, flags=re.S)
    if count != 1:
        raise ValueError(f"expected exactly one Studio fixture replacement: {pattern!r}, got {count}")
    return result


def rewrite_snapshot(fixture):
    content_path = fixture / "brix/content.brix"
    content = content_path.read_text()
    content = replace_once(content, r"export rel derived top_runs = select \{ id: u.id, subject: u.subject \}",
                           "export rel derived top_runs = select { id: u.id, subject: u.subject, one: 1 }")
    content = replace_once(content, r"export rel derived case_confirmed =.*?export rel derived belief_cases = union distinct case_confirmed, case_sole, case_other", r'''export rel derived confirmation_cases = select { id: s.id, confirmed: c.run, fallback: false }
  from s in layer_subjects optional c in live_confirmed on c.subject == s.id
  otherwise { id: s.id, confirmed: "", fallback: true }
export rel derived fallback_cases = select { id: n.id, top: n.n, sole: t.id, eligible: true }
  from n in top_count optional t in top_runs on t.subject == n.id && t.one == n.n
  otherwise { id: n.id, top: n.n, sole: "", eligible: true }
export rel derived belief_cases = select { id: s.id, confirmed: "", sole: n.sole, top: n.top }
  from s in confirmation_cases optional n in fallback_cases on n.id == s.id && n.eligible == s.fallback
  otherwise { id: s.id, confirmed: s.confirmed, sole: "", top: 0 }''')
    content_path.write_text(content)

    music_path = fixture / "brix/music.brix"
    music = music_path.read_text()
    music = replace_once(music, r"rel derived lines_heard = select \{", "rel derived lines_heard = select { a10_ready: 2,")
    music = replace_once(music, r"rel derived ask_ready =.*?rel derived harmony_asks = union distinct ask_ready, ask_no_voice, ask_no_line, ask_unasked", r'''fn a10_line_status(known: Int): Int = match known == 0 { true => 0 false => 1 }
rel derived a10_reuse_ready = select { voice: p.voice, allowed: p.allowed, ready: 2 } from p in voices::reuse
rel derived a10_harmony_voice = select { id: q.id, voice: q.voice, line: q.line, known: 2, vlow: v.low, vhigh: v.high }
  from q in voices::harmony_requests optional v in voice_range on v.voice == q.voice
  otherwise { id: q.id, voice: q.voice, line: q.line, known: 0, vlow: 0, vhigh: 0 }
rel derived a10_harmony_line = select { id: q.id, voice: q.voice, known: 2, vlow: q.vlow, vhigh: q.vhigh, llow: l.low, lhigh: l.high }
  from q in a10_harmony_voice optional l in lines_heard on l.id == q.line && l.a10_ready == q.known
  otherwise { id: q.id, voice: q.voice, known: a10_line_status(q.known), vlow: 0, vhigh: 0, llow: 0, lhigh: 0 }
rel derived harmony_asks = select { id: q.id, known: q.known, allowed: p.allowed, vlow: q.vlow, vhigh: q.vhigh, llow: q.llow, lhigh: q.lhigh }
  from q in a10_harmony_line optional p in a10_reuse_ready on p.voice == q.voice && p.ready == q.known
  otherwise { id: q.id, known: q.known, allowed: false, vlow: 0, vhigh: 0, llow: 0, lhigh: 0 }''')
    music = replace_once(music, r"rel derived lift_found =.*?rel derived lift_cases = union distinct lift_measured, lift_unmeasured", r'''rel derived lift_cases = select { id: b.id, belief: b.belief, found: 1, from_total: e.from_total, from_n: e.from_n,
  to_total: e.to_total, to_n: e.to_n, by: e.by }
  from b in lift_basis optional e in lift_eval on e.id == b.id
  otherwise { id: b.id, belief: b.belief, found: 0, from_total: 0, from_n: 1, to_total: 0, to_n: 1, by: 0 }''')
    music_path.write_text(music)
