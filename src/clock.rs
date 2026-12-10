//! L'heure en points : quand un chiffre change, ses points glissent vers leur nouvelle place,
//! ceux de trop se fondent dans un voisin, ceux qui manquent en sortent.
use crate::DotSlot;

// 5 × 7 points par chiffre, 17 allumés au plus.
const GLYPHS: [[&str; 7]; 10] = [
    [".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."],
    ["..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###."],
    [".###.", "#...#", "....#", "...#.", "..#..", ".#...", "#####"],
    ["####.", "....#", "....#", ".###.", "....#", "....#", "####."],
    ["...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#."],
    ["#####", "#....", "####.", "....#", "....#", "#...#", ".###."],
    ["..##.", ".#...", "#....", "####.", "#...#", "#...#", ".###."],
    ["#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#..."],
    [".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###."],
    [".###.", "#...#", "#...#", ".####", "....#", "...#.", ".##.."],
];

fn cells(n: usize) -> Vec<(f32, f32)> {
    let mut out = Vec::new();
    for (r, line) in GLYPHS[n].iter().enumerate() {
        for (c, ch) in line.chars().enumerate() {
            if ch == '#' {
                out.push((c as f32, r as f32));
            }
        }
    }
    out
}

/// Où va chaque point pour dessiner `n` : les trajets les plus courts d'abord.
pub fn morph(from: &[DotSlot], n: usize) -> Vec<DotSlot> {
    let to = cells(n);
    let from: Vec<DotSlot> = if from.is_empty() {
        (0..17).map(|i| to.get(i).map_or(DotSlot { c: 2.0, r: 3.0, on: false }, |&(c, r)| DotSlot { c, r, on: true })).collect()
    } else {
        from.to_vec()
    };
    let far = |a: &DotSlot, b: (f32, f32)| ((a.c - b.0).powi(2) + (a.r - b.1).powi(2)).sqrt();
    let mut pairs: Vec<(f32, usize, usize)> = Vec::with_capacity(from.len() * to.len());
    for (i, a) in from.iter().enumerate() {
        for (j, &b) in to.iter().enumerate() {
            pairs.push((far(a, b) + if a.on { 0.0 } else { 3.0 }, i, j));
        }
    }
    pairs.sort_by(|x, y| x.0.total_cmp(&y.0));
    let mut next: Vec<Option<(f32, f32)>> = vec![None; from.len()];
    let mut taken = vec![false; to.len()];
    for (_, i, j) in pairs {
        if next[i].is_none() && !taken[j] {
            next[i] = Some(to[j]);
            taken[j] = true;
        }
    }
    from.iter()
        .zip(next)
        .map(|(a, n)| match n {
            Some((c, r)) => DotSlot { c, r, on: true },
            None => {
                let (c, r) = *to.iter().min_by(|x, y| far(a, **x).total_cmp(&far(a, **y))).unwrap();
                DotSlot { c, r, on: false }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_digit_is_drawn_once() {
        let mut slots = morph(&[], 8);
        for n in [3, 1, 0, 7, 4, 9, 2, 5, 6, 8] {
            slots = morph(&slots, n);
            let mut on: Vec<_> = slots.iter().filter(|s| s.on).map(|s| (s.c as i32, s.r as i32)).collect();
            on.sort();
            let mut want: Vec<_> = cells(n).iter().map(|&(c, r)| (c as i32, r as i32)).collect();
            want.sort();
            assert_eq!(on, want, "digit {n}");
            assert_eq!(slots.len(), 17);
        }
    }
}
