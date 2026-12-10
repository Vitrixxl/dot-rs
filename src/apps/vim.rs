//! Les touches de Vim sur un texte, sans interface : portage de VimEdit.qml (qui reste la spec).
//! Le plus courant seulement : déplacements, opérateurs d c y sur un mouvement, visuel, coller, annuler.
//! Les positions sont en caractères ; la fenêtre convertit en octets pour Slint.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Normal,
    Insert,
    Visual,
    VLine,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Normal => "normal",
            Mode::Insert => "insert",
            Mode::Visual => "visual",
            Mode::VLine => "visual line",
        }
    }
}

struct Mv {
    to: usize,
    lines: bool,
    keep: Option<bool>, // j k gardent la colonne, Entrée va au premier mot ; G gg n'en disent rien
    incl: bool,
}

type Snap = (Vec<char>, usize);

pub struct Vim {
    pub t: Vec<char>,
    pub cur: usize,
    pub mode: Mode,
    pub pending: String, // opérateur ou préfixe en attente : d c y g r, dg cg yg
    count: usize,
    reg: (Vec<char>, bool), // le texte copié, et s'il est en lignes
    anchor: usize,          // début de la sélection visuelle
    head: usize,            // le curseur en visuel
    want: Option<usize>,    // la colonne visée par j et k
    pub sel: Option<(usize, usize)>, // la sélection à montrer : (ancre, curseur)
    undo: Vec<Snap>,
    redo: Vec<Snap>,
    typed_from: Option<Snap>, // le texte d'avant le mode insertion : une frappe entière s'annule d'un coup
}

fn blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

impl Vim {
    pub fn new(vim: bool) -> Self {
        Vim {
            t: Vec::new(),
            cur: 0,
            mode: if vim { Mode::Normal } else { Mode::Insert },
            pending: String::new(),
            count: 0,
            reg: (Vec::new(), false),
            anchor: 0,
            head: 0,
            want: None,
            sel: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typed_from: None,
        }
    }

    /// Un nouveau texte (page ouverte, relue) : l'historique ne vaut plus.
    pub fn load(&mut self, text: &str, vim: bool) {
        self.t = text.chars().collect();
        self.cur = 0;
        self.sel = None;
        self.undo.clear();
        self.redo.clear();
        self.typed_from = None;
        self.reset(vim);
    }

    pub fn reset(&mut self, vim: bool) {
        self.mode = if vim { Mode::Normal } else { Mode::Insert };
        self.pending.clear();
        self.count = 0;
        self.sel = None;
    }

    // ── Le texte ────────────────────────────────────────────────────────────
    fn at(&self, p: usize) -> Option<char> {
        self.t.get(p).copied()
    }
    fn len(&self) -> usize {
        self.t.len()
    }
    pub fn ls(&self, p: usize) -> usize {
        let p = p.min(self.len());
        self.t[..p].iter().rposition(|&c| c == '\n').map_or(0, |i| i + 1)
    }
    pub fn le(&self, p: usize) -> usize {
        let p = p.min(self.len());
        self.t[p..].iter().position(|&c| c == '\n').map_or(self.len(), |i| p + i)
    }
    fn last(&self, p: usize) -> usize {
        self.ls(p).max(self.le(p).saturating_sub(1)) // le dernier caractère où le curseur peut être
    }
    fn first(&self, p: usize) -> usize {
        let (mut i, e) = (self.ls(p), self.le(p));
        while i < e && blank(self.t[i]) {
            i += 1;
        }
        i
    }
    fn kind(&self, p: usize) -> u8 {
        match self.at(p) {
            None => 0,
            Some(c) if c.is_whitespace() => 0,
            Some(c) if c.is_alphanumeric() || c == '_' => 1,
            _ => 2,
        }
    }
    fn fwd(&self, mut p: usize) -> usize {
        let k = self.kind(p);
        if k != 0 {
            while p < self.len() && self.kind(p) == k {
                p += 1;
            }
        }
        while p < self.len() && self.kind(p) == 0 && !(self.at(p) == Some('\n') && self.at(p + 1) == Some('\n')) {
            p += 1;
        }
        if self.at(p) == Some('\n') { p + 1 } else { p }
    }
    fn end(&self, mut p: usize) -> usize {
        p += 1;
        while p < self.len() && self.kind(p) == 0 {
            p += 1;
        }
        let k = self.kind(p);
        while p + 1 < self.len() && self.kind(p + 1) == k {
            p += 1;
        }
        p.min(self.len().saturating_sub(1))
    }
    fn back(&self, mut p: usize) -> usize {
        if p == 0 {
            return 0;
        }
        p -= 1;
        while p > 0 && self.kind(p) == 0 {
            p -= 1;
        }
        let k = self.kind(p);
        while p > 0 && self.kind(p - 1) == k {
            p -= 1;
        }
        p
    }
    /// n lignes plus bas (ou haut), à la même colonne.
    fn line(&mut self, p: usize, n: isize) -> usize {
        let want = *self.want.get_or_insert(p - self.ls(p));
        let mut s = self.ls(p);
        for _ in 0..n.unsigned_abs() {
            if n > 0 {
                let e = self.le(s);
                if e >= self.len() {
                    break;
                }
                s = e + 1;
            } else {
                if s == 0 {
                    break;
                }
                s = self.ls(s - 1);
            }
        }
        (s + want).min(self.last(s))
    }
    fn nth(&self, n: usize) -> usize {
        let mut s = 0;
        for _ in 1..n {
            let e = self.le(s);
            if e >= self.len() {
                break;
            }
            s = e + 1;
        }
        s
    }

    /// Où mène un mouvement, et si l'opérateur prend des lignes entières ou le caractère d'arrivée.
    fn motion(&mut self, k: &str, p: usize, n: usize) -> Option<Mv> {
        let mv = |to| Some(Mv { to, lines: false, keep: None, incl: false });
        let ln = |to, keep| Some(Mv { to, lines: true, keep, incl: false });
        match k {
            "h" | "Left" | "Backspace" => mv(self.ls(p).max(p.saturating_sub(n))),
            "l" | "Right" | " " => mv(self.le(p).min(p + n)),
            "j" | "Down" | "Return" => ln(self.line(p, n as isize), Some(k != "Return")),
            "k" | "Up" => ln(self.line(p, -(n as isize)), Some(true)),
            "0" | "Home" => mv(self.ls(p)),
            "^" => mv(self.first(p)),
            "$" | "End" => mv(self.le(p)),
            "w" => mv((0..n).fold(p, |q, _| self.fwd(q))),
            "e" => Some(Mv { to: (0..n).fold(p, |q, _| self.end(q)), lines: false, keep: None, incl: true }),
            "b" => mv((0..n).fold(p, |q, _| self.back(q))),
            "G" => ln(if self.count > 0 { self.nth(self.count) } else { self.ls(self.len()) }, None),
            "gg" => ln(self.nth(self.count.max(1)), None),
            _ => None,
        }
    }

    fn visual(&self) -> bool {
        matches!(self.mode, Mode::Visual | Mode::VLine)
    }
    fn go(&mut self, p: usize) {
        if self.visual() {
            self.head = p;
            self.show_sel();
        } else {
            self.sel = None;
            self.cur = if self.mode == Mode::Normal { p.min(self.last(p)) } else { p };
        }
    }
    /// La sélection va de l'ancre à la tête, le curseur sur la tête.
    fn show_sel(&mut self) {
        let (a, h, len) = (self.anchor, self.head, self.len());
        let down = h >= a;
        let s = if self.mode == Mode::VLine {
            if down { (self.ls(a), self.le(h)) } else { (self.le(a), self.ls(h)) }
        } else if down {
            (a, (h + 1).min(len))
        } else {
            ((a + 1).min(len), h)
        };
        self.sel = Some(s);
        self.cur = s.1;
    }
    fn remove(&mut self, a: usize, b: usize) {
        let b = b.min(self.len());
        if a < b {
            self.t.drain(a..b);
        }
    }
    fn insert(&mut self, p: usize, s: &[char]) {
        let p = p.min(self.len());
        self.t.splice(p..p, s.iter().copied());
    }
    fn cut(&mut self, a: usize, b: usize, change: bool) {
        let b = b.min(self.len());
        self.reg = (self.t[a..b].to_vec(), false);
        self.remove(a, b);
        if change {
            return self.to_insert(a);
        }
        self.mode = Mode::Normal;
        let a = a.min(self.len());
        self.cur = a.min(self.last(a));
    }
    /// Un opérateur sur [a, b[ ; en lignes, a et b sont dans la première et la dernière.
    fn apply(&mut self, op: &str, a: usize, b: usize, lines: bool) {
        self.sel = None;
        if !lines {
            if op == "y" {
                self.reg = (self.t[a..b.min(self.len())].to_vec(), false);
                self.mode = Mode::Normal;
                self.cur = a.min(self.last(a));
            } else {
                self.cut(a, b, op == "c");
            }
            return;
        }
        let (mut a, b) = (self.ls(a), self.le(b));
        let mut r = self.t[a..b].to_vec();
        r.push('\n');
        self.reg = (r, true);
        if op == "y" {
            self.mode = Mode::Normal;
            self.cur = self.cur.min(self.last(self.cur));
            return;
        }
        if op == "c" {
            let f = self.first(a);
            self.remove(f, b);
            return self.to_insert(f);
        }
        if b < self.len() {
            self.remove(a, b + 1);
        } else if a > 0 {
            self.remove(a - 1, b);
            a = self.ls(a - 1);
        } else {
            self.remove(a, b);
        }
        self.mode = Mode::Normal;
        self.cur = self.first(a.min(self.len()));
    }
    fn paste(&mut self, before: bool) {
        let (p, n) = (self.cur, self.count.max(1));
        if self.reg.0.is_empty() {
            return;
        }
        if self.reg.1 {
            let mut one = self.reg.0.clone();
            if one.last() != Some(&'\n') {
                one.push('\n');
            }
            let t = one.repeat(n);
            if before {
                let s = self.ls(p);
                self.insert(s, &t);
                self.cur = self.first(s);
            } else if self.le(p) >= self.len() {
                let mut t2 = vec!['\n'];
                t2.extend_from_slice(&t[..t.len() - 1]);
                let l = self.len();
                self.insert(l, &t2);
                self.cur = self.first(self.le(p) + 1);
            } else {
                let at = self.le(p) + 1;
                self.insert(at, &t);
                self.cur = self.first(at);
            }
        } else {
            let at = if before || self.le(p) == self.ls(p) { p } else { p + 1 };
            let t = self.reg.0.repeat(n);
            self.insert(at, &t);
            self.cur = at + t.len() - 1;
        }
    }
    fn to_insert(&mut self, p: usize) {
        self.sel = None;
        self.mode = Mode::Insert;
        self.cur = p;
    }
    fn restore(&mut self, from_undo: bool) {
        let (src, dst) = if from_undo { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        if let Some((t, c)) = src.pop() {
            dst.push((std::mem::replace(&mut self.t, t), self.cur));
            self.cur = c.min(self.len());
            self.cur = self.cur.min(self.last(self.cur));
        }
    }

    /// Une touche, nommée comme dans VimEdit.qml (« Escape », « Up », « C-r », « x »…).
    /// Vrai : monter vers le titre (k sur la première ligne).
    pub fn key(&mut self, k: &str) -> bool {
        let before = (self.t.clone(), self.cur); // ponytail: copie à chaque touche, un journal d'opérations si les notes deviennent énormes
        let was = self.mode;
        let up = self.step(k);
        if self.mode == Mode::Insert && was != Mode::Insert {
            self.typed_from = Some(before);
        } else if self.mode != Mode::Insert && !matches!(k, "u" | "C-r") && self.t != before.0 {
            self.undo.push(before);
            self.redo.clear();
        }
        up
    }

    fn step(&mut self, k: &str) -> bool {
        let visual = self.visual();
        let p = if visual { self.head } else { self.cur };
        if self.mode == Mode::Insert {
            if k == "Escape" {
                if let Some(s) = self.typed_from.take().filter(|s| s.0 != self.t) {
                    self.undo.push(s);
                    self.redo.clear();
                }
                self.mode = Mode::Normal;
                self.cur = self.ls(p).max(p.saturating_sub(1));
                self.want = None;
            }
            return false;
        }
        if k == "Escape" {
            self.pending.clear();
            self.count = 0;
            if visual {
                self.mode = Mode::Normal;
                self.go(p);
            }
            return false;
        }
        if self.pending == "r" {
            self.pending.clear();
            let mut c = k.chars();
            if let (Some(c), None) = (c.next(), c.next())
                && self.le(p) > p
            {
                self.t[p] = c;
                self.cur = p;
            }
            return false;
        }
        if let Some(d) = k.parse::<usize>().ok().filter(|_| k.len() == 1 && (k != "0" || self.count > 0)) {
            self.count = self.count * 10 + d;
            return false;
        }
        let n = self.count.max(1);
        if (k == "k" || k == "Up") && self.pending.is_empty() && !visual && self.ls(p) == 0 {
            self.count = 0;
            return true;
        }
        let mut m = k;
        if self.pending.ends_with('g') {
            self.pending.pop();
            if k != "g" {
                self.count = 0;
                self.pending.clear();
                return false;
            }
            m = "gg";
        } else if k == "g" {
            self.pending.push('g');
            return false;
        }
        if !matches!(m, "j" | "k" | "Up" | "Down") {
            self.want = None;
        }

        // Un opérateur attend son mouvement : dw, ce, y$, dd…
        if !self.pending.is_empty() {
            let op = std::mem::take(&mut self.pending);
            if m == op {
                let e2 = self.line(p, n as isize - 1);
                self.want = None;
                self.apply(&op, p, e2, true);
                self.count = 0;
                return false;
            }
            let mv = self.motion(if m == "w" && op == "c" { "e" } else { m }, p, n); // cw change jusqu'au bout du mot
            self.count = 0;
            let Some(mv) = mv else { return false };
            if mv.lines && mv.keep == Some(false) {
                return false;
            }
            let a = p.min(mv.to);
            let b = if m == "w" { mv.to.min(self.le(p)) } else { p.max(mv.to) }; // dw s'arrête au bout de la ligne
            if mv.lines {
                self.apply(&op, a, b, true);
            } else {
                self.apply(&op, a, b + usize::from(mv.incl || (m == "w" && op == "c")), false);
            }
            return false;
        }

        if let Some(mv) = self.motion(m, p, n) {
            let to = if mv.lines && mv.keep != Some(true) { self.first(mv.to) } else { mv.to };
            self.go(to);
            self.count = 0;
            return false;
        }
        self.count = 0;

        if visual {
            let (a, b) = (self.anchor.min(self.head), self.anchor.max(self.head));
            let vl = self.mode == Mode::VLine;
            let end = if vl { b } else { b + 1 };
            match m {
                "v" | "V" => {
                    let to = if m == "v" { Mode::Visual } else { Mode::VLine };
                    if self.mode == to {
                        self.mode = Mode::Normal;
                        self.go(p);
                    } else {
                        self.mode = to;
                        self.show_sel();
                    }
                }
                "d" | "x" => self.apply("d", a, end, vl),
                "c" | "s" => self.apply("c", a, end, vl),
                "y" => {
                    self.apply("y", a, end, vl);
                    let s = if vl { self.ls(a) } else { a };
                    self.cur = s.min(self.last(a));
                }
                "o" => {
                    std::mem::swap(&mut self.anchor, &mut self.head);
                    self.show_sel();
                }
                _ => {}
            }
            return false;
        }

        match m {
            "i" => self.to_insert(p),
            "a" => self.to_insert(self.le(p).min(p + usize::from(self.le(p) > self.ls(p)))),
            "I" => self.to_insert(self.first(p)),
            "A" => self.to_insert(self.le(p)),
            "o" => {
                let e2 = self.le(p);
                self.insert(e2, &['\n']);
                self.to_insert(e2 + 1);
            }
            "O" => {
                let s = self.ls(p);
                self.insert(s, &['\n']);
                self.to_insert(s);
            }
            "x" => {
                if self.le(p) > p {
                    self.cut(p, self.le(p).min(p + n), false)
                }
            }
            "X" => {
                if p > self.ls(p) {
                    self.cut(self.ls(p).max(p.saturating_sub(n)), p, false)
                }
            }
            "s" => self.cut(p, self.le(p).min(p + n), true),
            "D" => self.cut(p, self.le(p), false),
            "C" => self.cut(p, self.le(p), true),
            "S" => self.apply("c", p, p, true),
            "Y" => {
                let e2 = self.line(p, n as isize - 1);
                self.apply("y", p, e2, true);
                self.want = None;
            }
            "p" => {
                self.count = n;
                self.paste(false);
                self.count = 0;
            }
            "P" => {
                self.count = n;
                self.paste(true);
                self.count = 0;
            }
            "u" => (0..n).for_each(|_| self.restore(true)),
            "C-r" => (0..n).for_each(|_| self.restore(false)),
            "J" => {
                let e2 = self.le(p);
                if e2 < self.len() {
                    let mut q = e2 + 1;
                    while q < self.len() && blank(self.t[q]) {
                        q += 1;
                    }
                    self.remove(e2, q);
                    self.insert(e2, &[' ']);
                    self.cur = e2;
                }
            }
            "r" => self.pending = "r".into(),
            "d" | "c" | "y" => {
                self.pending = m.into();
                self.count = if n > 1 { n } else { 0 };
            }
            "v" | "V" => {
                self.mode = if m == "v" { Mode::Visual } else { Mode::VLine };
                self.anchor = p;
                self.head = p;
                self.show_sel();
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tape une suite de touches ; « <Esc> », « <C-r> »… pour les touches nommées.
    fn run(text: &str, cur: usize, keys: &str) -> Vim {
        let mut v = Vim::new(true);
        v.load(text, true);
        v.cur = cur;
        let mut rest = keys;
        while let Some(c) = rest.chars().next() {
            let k = if c == '<' {
                let e = rest.find('>').unwrap();
                let name = &rest[1..e];
                rest = &rest[e + 1..];
                match name {
                    "Esc" => "Escape".to_string(),
                    n => n.to_string(),
                }
            } else {
                rest = &rest[c.len_utf8()..];
                c.to_string()
            };
            // En insertion, le TextInput écrit lui-même : on le simule.
            if v.mode == Mode::Insert && k != "Escape" {
                let ch: Vec<char> = k.chars().collect();
                v.t.splice(v.cur..v.cur, ch.iter().copied());
                v.cur += ch.len();
            } else {
                v.key(&k);
            }
        }
        v
    }
    fn s(v: &Vim) -> String {
        v.t.iter().collect()
    }

    #[test]
    fn motions() {
        let t = "hello world foo\n  second line\nthird";
        assert_eq!(run(t, 0, "w").cur, 6);
        assert_eq!(run(t, 0, "2w").cur, 12);
        assert_eq!(run(t, 0, "e").cur, 4);
        assert_eq!(run(t, 12, "b").cur, 6);
        assert_eq!(run(t, 0, "$").cur, 14); // sur le dernier caractère en normal
        assert_eq!(run(t, 5, "0").cur, 0);
        assert_eq!(run(t, 0, "j^").cur, 18);
        assert_eq!(run(t, 3, "j").cur, 19);
        assert_eq!(run(t, 3, "jjk").cur, 19);
        assert_eq!(run(t, 3, "G").cur, 30);
        assert_eq!(run(t, 30, "gg").cur, 0);
        assert_eq!(run(t, 0, "2G").cur, 18);
        assert_eq!(run(t, 0, "lllh").cur, 2);
        assert!(run(t, 3, "").key("k")); // k sur la première ligne : vers le titre
    }

    #[test]
    fn operators() {
        let t = "one two three\nfour five\nsix";
        assert_eq!(s(&run(t, 0, "dw")), "two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "d2w")), "three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "dd")), "four five\nsix");
        assert_eq!(s(&run(t, 0, "2dd")), "six");
        assert_eq!(s(&run(t, 24, "dd")), "one two three\nfour five");
        assert_eq!(s(&run(t, 0, "dj")), "six");
        assert_eq!(s(&run(t, 4, "d$")), "one \nfour five\nsix");
        assert_eq!(s(&run(t, 4, "D")), "one \nfour five\nsix");
        assert_eq!(s(&run(t, 0, "de")), " two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "cwONE<Esc>")), "ONE two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "ccnew<Esc>")), "new\nfour five\nsix");
        assert_eq!(s(&run(t, 4, "Cx<Esc>")), "one x\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "yyp")), "one two three\none two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "YP")), "one two three\none two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "ywP")), "one one two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "x")), "ne two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "3x")), " two three\nfour five\nsix");
        assert_eq!(s(&run(t, 2, "X")), "oe two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "sO<Esc>")), "One two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "SX<Esc>")), "X\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "J")), "one two three four five\nsix");
        assert_eq!(s(&run(t, 0, "rO")), "One two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "ddp")), "four five\none two three\nsix");
        assert_eq!(s(&run(t, 24, "ddP")), "one two three\nsix\nfour five");
        assert_eq!(s(&run(t, 0, "xp")), "noe two three\nfour five\nsix");
        assert_eq!(s(&run(t, 0, "dwu")), t);
        assert_eq!(s(&run(t, 0, "dwddu<C-r>")), "four five\nsix");
        assert_eq!(s(&run(t, 0, "dwx2u")), t);
    }

    #[test]
    fn insert_and_visual() {
        let t = "ab\ncd";
        assert_eq!(s(&run(t, 0, "iX<Esc>")), "Xab\ncd");
        assert_eq!(s(&run(t, 0, "aX<Esc>")), "aXb\ncd");
        assert_eq!(s(&run(t, 1, "IX<Esc>")), "Xab\ncd");
        assert_eq!(s(&run(t, 0, "AX<Esc>")), "abX\ncd");
        assert_eq!(s(&run(t, 0, "oX<Esc>")), "ab\nX\ncd");
        assert_eq!(s(&run(t, 3, "OX<Esc>")), "ab\nX\ncd");
        assert_eq!(s(&run(t, 0, "iXY<Esc>u")), t); // une frappe s'annule d'un coup
        let v = run(t, 0, "iX<Esc>");
        assert_eq!((v.mode, v.cur), (Mode::Normal, 0));
        assert_eq!(s(&run(t, 0, "vld")), "\ncd");
        assert_eq!(s(&run(t, 0, "Vjd")), "");
        assert_eq!(s(&run(t, 0, "Vd")), "cd");
        assert_eq!(s(&run(t, 0, "vlyP")), "abab\ncd");
        assert_eq!(s(&run(t, 0, "vcZ<Esc>")), "Zb\ncd");
        let v = run(t, 0, "vl");
        assert_eq!((v.mode, v.sel), (Mode::Visual, Some((0, 2))));
        let v = run(t, 0, "Vj");
        assert_eq!((v.mode, v.sel), (Mode::VLine, Some((0, 5))));
        let v = run(t, 0, "vl<Esc>");
        assert_eq!((v.mode, v.sel, v.cur), (Mode::Normal, None, 1));
        let v = run(t, 0, "d");
        assert_eq!(v.pending, "d");
        assert_eq!(run(t, 0, "d<Esc>").pending, "");
    }
}
