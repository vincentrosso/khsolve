// cards, a 5-7 card hand ranker and a range-string reader. No dependencies.
pub type Card = u8; // rank * 4 + suit; rank 0 = deuce .. 12 = ace; suit c d h s

const RANKS: &str = "23456789TJQKA";
const SUITS: &str = "cdhs";

pub fn card_from_str(s: &str) -> Result<Card, String> {
    let b = s.as_bytes();
    if b.len() != 2 {
        return Err(format!("card {s}: want two characters like Td"));
    }
    let r = RANKS.find((b[0] as char).to_ascii_uppercase()).ok_or_else(|| format!("card {s}: bad rank"))?;
    let u = SUITS.find((b[1] as char).to_ascii_lowercase()).ok_or_else(|| format!("card {s}: bad suit"))?;
    Ok((r * 4 + u) as Card)
}

pub fn card_to_string(c: Card) -> String {
    let r = RANKS.as_bytes()[(c >> 2) as usize] as char;
    let u = SUITS.as_bytes()[(c & 3) as usize] as char;
    format!("{r}{u}")
}

/// the higher card first, as the heads-up tool prints hands
pub fn hand_to_string(a: Card, b: Card) -> String {
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    format!("{}{}", card_to_string(hi), card_to_string(lo))
}

pub fn hand_from_str(s: &str) -> Result<(Card, Card), String> {
    if s.len() != 4 || !s.is_ascii() {
        return Err(format!("hand {s}: want four characters like AhKd"));
    }
    let (a, b) = (card_from_str(&s[0..2])?, card_from_str(&s[2..4])?);
    if a == b {
        return Err(format!("hand {s}: the same card twice"));
    }
    Ok(if a > b { (a, b) } else { (b, a) })
}

fn straight(m: u16) -> Option<u32> {
    for hi in (4..13).rev() {
        let need = 0x1fu16 << (hi - 4);
        if m & need == need {
            return Some(hi as u32);
        }
    }
    if m & 0x100f == 0x100f {
        return Some(3); // the wheel: five high
    }
    None
}

/// the top k ranks of a rank mask, packed four bits each
fn top(m: u16, k: usize) -> u32 {
    let (mut v, mut n) = (0u32, 0usize);
    for r in (0..13).rev() {
        if (m >> r) & 1 == 1 {
            v = (v << 4) | r as u32;
            n += 1;
            if n == k {
                break;
            }
        }
    }
    v
}

/// a number that is higher for the better poker hand; 5, 6 or 7 cards
pub fn eval(cards: &[Card]) -> u32 {
    let mut rc = [0u8; 13];
    let mut sm = [0u16; 4];
    let mut sc = [0u8; 4];
    let mut rm = 0u16;
    for &c in cards {
        let (r, s) = ((c >> 2) as usize, (c & 3) as usize);
        rc[r] += 1;
        sm[s] |= 1 << r;
        sc[s] += 1;
        rm |= 1 << r;
    }
    let flush = (0..4).find(|&s| sc[s] >= 5);
    if let Some(s) = flush {
        if let Some(h) = straight(sm[s]) {
            return (8 << 20) | h;
        }
    }
    let (mut quad, mut trips, mut pairs) = (None, [None; 2], [None; 3]);
    for r in (0..13usize).rev() {
        match rc[r] {
            4 => quad = Some(r as u32),
            3 => {
                if trips[0].is_none() {
                    trips[0] = Some(r as u32)
                } else if trips[1].is_none() {
                    trips[1] = Some(r as u32)
                }
            }
            2 => {
                if let Some(slot) = pairs.iter_mut().find(|p| p.is_none()) {
                    *slot = Some(r as u32)
                }
            }
            _ => {}
        }
    }
    if let Some(q) = quad {
        return (7 << 20) | (q << 4) | top(rm & !(1 << q), 1);
    }
    if let Some(t) = trips[0] {
        let second = match (trips[1], pairs[0]) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        if let Some(p) = second {
            return (6 << 20) | (t << 4) | p;
        }
    }
    if let Some(s) = flush {
        return (5 << 20) | top(sm[s], 5);
    }
    if let Some(h) = straight(rm) {
        return (4 << 20) | h;
    }
    if let Some(t) = trips[0] {
        return (3 << 20) | (t << 8) | top(rm & !(1 << t), 2);
    }
    if let (Some(a), Some(b)) = (pairs[0], pairs[1]) {
        return (2 << 20) | (a << 8) | (b << 4) | top(rm & !(1 << a) & !(1 << b), 1);
    }
    if let Some(p) = pairs[0] {
        return (1 << 20) | (p << 12) | top(rm & !(1 << p), 3);
    }
    top(rm, 5)
}

fn rank_of(c: u8) -> Result<usize, String> {
    RANKS.find((c as char).to_ascii_uppercase()).ok_or_else(|| format!("bad rank {}", c as char))
}

/// "AKs" / "AKo" / "AK" / "TT" -> (high rank, low rank, 's' | 'o' | 'b')
fn shape(t: &str) -> Result<(usize, usize, char), String> {
    let b = t.as_bytes();
    if b.len() < 2 || b.len() > 3 {
        return Err(format!("range part {t}"));
    }
    let (a, c) = (rank_of(b[0])?, rank_of(b[1])?);
    let k = if b.len() == 3 {
        match b[2].to_ascii_lowercase() {
            b's' => 's',
            b'o' => 'o',
            _ => return Err(format!("range part {t}")),
        }
    } else {
        'b'
    };
    if a == c && k != 'b' {
        return Err(format!("range part {t}: a pair is neither suited nor offsuit"));
    }
    Ok((a.max(c), a.min(c), k))
}

fn expand(hi: usize, lo: usize, k: char, w: f32, out: &mut Vec<(Card, Card, f32)>) {
    for s1 in 0..4u8 {
        for s2 in 0..4u8 {
            if hi == lo {
                if s1 > s2 {
                    out.push(((hi as u8) * 4 + s1, (lo as u8) * 4 + s2, w));
                }
            } else if (s1 == s2 && k != 'o') || (s1 != s2 && k != 's') {
                out.push(((hi as u8) * 4 + s1, (lo as u8) * 4 + s2, w));
            }
        }
    }
}

/// "66+,AJs+,KQo,QQ-22,AQs-A2s,T9s:0.5,AhKd" -> every combo with its weight (a later part overrides an earlier one)
pub fn parse_range(s: &str) -> Result<Vec<(Card, Card, f32)>, String> {
    let mut raw = Vec::new();
    for part in s.split(',').map(|p| p.trim()).filter(|p| !p.is_empty()) {
        let (t, w) = match part.split_once(':') {
            Some((t, w)) => (t, w.parse::<f32>().map_err(|_| format!("range weight in {part}"))?.clamp(0.0, 1.0)),
            None => (part, 1.0),
        };
        if t.len() == 4 {
            if let Ok((a, b)) = hand_from_str(t) {
                raw.push((a, b, w));
                continue;
            }
        }
        if let Some((x, y)) = t.split_once('-') {
            let ((h1, l1, k1), (h2, l2, k2)) = (shape(x)?, shape(y)?);
            if k1 != k2 {
                return Err(format!("range part {t}: both ends must be the same kind"));
            }
            if h1 == l1 && h2 == l2 {
                for r in h1.min(h2)..=h1.max(h2) {
                    expand(r, r, 'b', w, &mut raw);
                }
            } else if h1 == h2 {
                for l in l1.min(l2)..=l1.max(l2) {
                    expand(h1, l, k1, w, &mut raw);
                }
            } else if h1 - l1 == h2 - l2 {
                let gap = h1 - l1;
                for h in h1.min(h2)..=h1.max(h2) {
                    expand(h, h - gap, k1, w, &mut raw);
                }
            } else {
                return Err(format!("range part {t}: cannot read this span"));
            }
        } else if let Some(x) = t.strip_suffix('+') {
            let (h, l, k) = shape(x)?;
            if h == l {
                for r in h..13 {
                    expand(r, r, 'b', w, &mut raw);
                }
            } else {
                for r in l..h {
                    expand(h, r, k, w, &mut raw);
                }
            }
        } else {
            let (h, l, k) = shape(t)?;
            expand(h, l, k, w, &mut raw);
        }
    }
    let mut seen = std::collections::HashMap::new();
    for (a, b, w) in raw {
        seen.insert((a, b), w);
    }
    let mut out: Vec<(Card, Card, f32)> = seen.into_iter().filter(|(_, w)| *w > 0.0).map(|((a, b), w)| (a, b, w)).collect();
    out.sort_by(|x, y| (y.0, y.1).cmp(&(x.0, x.1)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn h(s: &str) -> u32 {
        let v: Vec<Card> = s.split(' ').map(|c| card_from_str(c).unwrap()).collect();
        eval(&v)
    }
    #[test]
    fn order() {
        let ladder = [
            "2c 7d 9h Js Kc 3d 4h",    // king high
            "2c 2d 9h Js Kc 3d 4h",    // pair
            "2c 2d 9h 9s Kc 3d 4h",    // two pair
            "2c 2d 2h Js Kc 3d 4h",    // trips
            "Ac 2d 3h 4s 5c Kd Kh",    // wheel
            "6c 2d 3h 4s 5c Kd Kh",    // six-high straight
            "2c 7c 9c Jc Kc 3d 4h",    // flush
            "2c 2d 2h Js Jc 3d 4h",    // full house
            "2c 2d 2h 2s Jc 3d 4h",    // quads
            "Ac 2c 3c 4c 5c Kd Kh",    // straight flush (wheel)
            "Tc Jc Qc Kc Ac 3d 4h",    // royal
        ];
        for w in ladder.windows(2) {
            assert!(h(w[0]) < h(w[1]), "{} should lose to {}", w[0], w[1]);
        }
        assert!(h("Ac Kd 9h 9s 4c 3d 2h") > h("Ac Qd 9h 9s 4c 3d 2h")); // kicker
        assert_eq!(h("Ac Kd 9h 9s 4c 4d 2h"), h("Ah Ks 9h 9s 4c 4d 3h")); // two pair, same kicker
        assert!(h("Ac Ad Kh Ks Qc Qd 2h") > h("Ac Ad Kh Ks Jc Jd 2h")); // third pair is the kicker
    }
    #[test]
    fn ranges() {
        assert_eq!(parse_range("AA").unwrap().len(), 6);
        assert_eq!(parse_range("AKs").unwrap().len(), 4);
        assert_eq!(parse_range("AKo").unwrap().len(), 12);
        assert_eq!(parse_range("AK").unwrap().len(), 16);
        assert_eq!(parse_range("TT+").unwrap().len(), 30);
        assert_eq!(parse_range("QQ-22").unwrap().len(), 66);
        assert_eq!(parse_range("AQs-A2s").unwrap().len(), 44);
        assert_eq!(parse_range("ATs+").unwrap().len(), 16);
        assert_eq!(parse_range("JTs-54s").unwrap().len(), 28);
        assert_eq!(parse_range("AhKd,AKs:0.5").unwrap().len(), 5);
    }
}
