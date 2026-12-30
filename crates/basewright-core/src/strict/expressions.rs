use super::*;

impl Scan<'_> {
    pub(super) fn field(&self, entity: &str, k: &str) -> Ty {
        let d = &self.c["entities"][entity];
        if let Some(f) = d["fields"].get(k).or(d["computed"].get(k)) {
            let ty = declared(f);
            if ty == Text && d["lifecycle"]["field"] == k && d["lifecycle"]["states"].is_array() {
                return Options(
                    list(&d["lifecycle"]["states"])
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect(),
                );
            }
            return ty;
        }
        match k {
            "id" => Text,
            "version" => Num,
            "created_at" | "updated_at" => DateTime,
            _ => Unknown,
        }
    }
    fn path(&self, entity: &str, p: &[String]) -> Ty {
        if p.is_empty() {
            return Unknown;
        }
        let mut p = p;
        while p.len() > 1
            && matches!(p[0].as_str(), "old" | "before")
            && self.c["entities"][entity]["fields"].get(&p[0]).is_none()
        {
            p = &p[1..];
        }
        let head = &p[0];
        if head == "user" && p.len() == 2 {
            return match p[1].as_str() {
                "name" | "via" | "mailbox" | "send_from" => Text,
                "roles" | "mailboxes" => List(Box::new(Text)),
                _ => Unknown,
            };
        }
        let mut t = self
            .vars
            .get(head)
            .cloned()
            .unwrap_or_else(|| self.field(entity, head));
        for k in &p[1..] {
            t = match t {
                Record(e) => self.field(&e, k),
                List(inner) => {
                    if let Record(e) = *inner {
                        List(Box::new(self.field(&e, k)))
                    } else {
                        Unknown
                    }
                }
                _ => Unknown,
            };
        }
        t
    }
    pub(super) fn option(&mut self, at: &str, expected: &Ty, actual: &Ty, src: &str) {
        if let (Options(values), Some(given)) = (expected, actual.choices()) {
            let outside: Vec<_> = given
                .iter()
                .filter(|x| !x.is_empty() && !values.contains(*x))
                .cloned()
                .collect();
            if !values.is_empty()
                && !outside.is_empty()
                && (outside.len() == given.len() || src == "default" || at.ends_with(".default"))
            {
                let fix = settings::suggest(&outside[0], values.iter().map(String::as_str));
                self.add(
                    at,
                    "option",
                    &format!("{outside:?}"),
                    format!(
                        "`{}` is outside the available options ({}). {fix}",
                        outside.join(", "),
                        values.join(", ")
                    ),
                );
            }
        }
    }
    pub(super) fn assign(&mut self, at: &str, want: &Ty, got: &Ty, src: &str) {
        // File fields accept either shape. The engine checks the file count at runtime.
        if let (File, List(items)) | (List(items), File) = (want, got) {
            if matches!(items.as_ref(), File) {
                return;
            }
        }
        self.option(at, want, got, src);
        if let (Record(target), Record(source)) = (want, got) {
            if !target.is_empty() && !source.is_empty() && target != source {
                self.add(
                    at,
                    "link",
                    &format!("{target}:{source}"),
                    format!("`{src}` points to {source}. Use a link to {target}."),
                );
            }
        }
        if let (List(expected), List(actual)) = (want, got) {
            if !expected.accepts(actual) {
                self.add(
                    at,
                    "items",
                    &format!("{}:{}", expected.label(), actual.label()),
                    format!(
                        "This list contains {}. Use items of type {}.",
                        actual.label(),
                        expected.label()
                    ),
                );
            }
        }
        if !want.accepts(got) {
            self.add(
                at,
                "result",
                &format!("{}:{}", want.label(), got.label()),
                format!(
                    "`{src}` gives {} and this needs {}. Change the value or its declared type.",
                    got.label(),
                    want.label()
                ),
            );
        }
    }
    pub(super) fn expr(&mut self, entity: &str, v: &Value, at: &str, expected: Ty) -> Ty {
        let Some(src) = v.as_str() else {
            let got = literal(v);
            if !v.is_null() {
                self.assign(at, &expected, &got, &v.to_string());
            }
            return got;
        };
        // Reuse syntax only. Variables, options and linked entities depend on
        // the binding at this particular call site.
        // The parser limits nesting, but a flat binary chain also produces
        // a deep tree. Count operators before recursively walking or dropping it.
        if src.len() > 4096
            || src
                .matches(['(', '+', '-', '*', '/', '!', '&', '|', '=', '<', '>', '%'])
                .count()
                > 192
        {
            return Unknown;
        }
        let ast = if let Some(parsed) = self.cache.get(src) {
            parsed.clone()
        } else {
            let Ok(parsed) = basewright_expr::parse(src) else {
                return Unknown;
            };
            let ast = std::rc::Rc::new(parsed);
            self.cache.insert(src.into(), ast.clone());
            ast
        };
        let got = self.infer(entity, &ast, at);
        self.assign(at, &expected, &got, src);
        got
    }
    fn need(&mut self, at: &str, e: &Expr, t: &Ty, want: &Ty) {
        if !want.accepts(t) {
            self.add(
                at,
                "operand",
                &format!("{}:{want:?}", e.text),
                format!("`{}` is {}. Use {} here.", e.text, t.label(), want.label()),
            )
        }
    }
    fn compare_values(&mut self, at: &str, a: &Ty, b: &Ty, x: &Expr, y: &Expr) {
        if matches!(a, Null | Unknown)
            || matches!(b, Null | Unknown)
            || matches!(a,Literal(s) if s.is_empty())
            || matches!(b,Literal(s) if s.is_empty())
        {
            return;
        }
        self.option(at, a, b, &x.text);
        self.option(at, b, a, &y.text);
        let pair = format!("{} and {}", x.text, y.text);
        if matches!(a, List(_)) != matches!(b, List(_)) {
            let (l, r) = if matches!(a, List(_)) { (x, y) } else { (y, x) };
            let hint = if l.text == "user.roles"
                && at.contains(".lifecycle.transitions.")
                && at.ends_with(".guard")
            {
                " or put `roles:` on the move"
            } else {
                ""
            };
            self.add(
                at,
                "list comparison",
                &pair,
                format!(
                    "`{}` is a list and `{}` is one value. Test `{} in {}`{hint}.",
                    l.text, r.text, r.text, l.text
                ),
            );
        } else if (a == &Num && b.text() || b == &Num && a.text())
            && !matches!((a,b),(Literal(x),_)|(_,Literal(x)) if x.parse::<f64>().is_ok())
        {
            self.add(at,"equality",&pair,format!("`{}` is {} and `{}` is {}, so they cannot be equal. Compare values of the same type.",x.text,a.label(),y.text,b.label()));
        }
    }
    fn infer(&mut self, en: &str, e: &Expr, at: &str) -> Ty {
        match &e.kind {
            Kind::Lit(v) => literal(v),
            Kind::Path(p) => self.path(en, p),
            Kind::List(items) => List(Box::new(common(
                items.iter().map(|v| self.infer(en, v, at)),
            ))),
            Kind::Not(x) | Kind::Neg(x) => {
                let want = if matches!(e.kind, Kind::Not(_)) {
                    Bool
                } else {
                    Num
                };
                let t = self.infer(en, x, at);
                self.need(at, x, &t, &want);
                if want.accepts(&t) {
                    want
                } else {
                    Unknown
                }
            }
            Kind::In(l, r) => {
                let a = self.infer(en, l, at);
                let b = self.infer(en, r, at);
                self.need(at, r, &b, &List(Box::new(Unknown)));
                if let (List(_), List(_), Kind::List(items)) = (&a, &b, &r.kind) {
                    if !items.is_empty()
                        && items.iter().all(|x| {
                            matches!(
                                x.kind,
                                Kind::Lit(Value::String(_) | Value::Number(_) | Value::Bool(_))
                            )
                        })
                    {
                        let tests = items
                            .iter()
                            .map(|x| format!("{} in {}", x.text, l.text))
                            .collect::<Vec<_>>()
                            .join(" || ");
                        let hint = if l.text == "user.roles"
                            && at.contains(".lifecycle.transitions.")
                            && at.ends_with(".guard")
                        {
                            " or put `roles:` on the move"
                        } else {
                            ""
                        };
                        self.add(at,"list membership",&l.text,format!("`{}` is a list and the choices are individual values. Test `{tests}`{hint}.",l.text));
                    }
                }
                if !matches!(r.kind, Kind::List(_)) {
                    if let List(inner) = &b {
                        self.option(at, &a, inner, &l.text);
                    }
                }
                if let Kind::List(items) = &r.kind {
                    for x in items {
                        if let Kind::Lit(v) = &x.kind {
                            self.option(at, &a, &literal(v), &l.text);
                            if v.is_number() && a.text() || v.is_string() && a == Num {
                                self.compare_values(at, &a, &literal(v), l, x);
                            }
                        }
                    }
                    if l.text == "user.roles" {
                        for x in items {
                            if let Kind::Lit(v) = &x.kind {
                                self.role(at, &literal(v))
                            }
                        }
                    }
                }
                if r.text == "user.roles" {
                    self.role(at, &a);
                }
                Bool
            }
            Kind::Bin(op, l, r) => {
                let a = self.infer(en, l, at);
                let b = self.infer(en, r, at);
                match op.as_str() {
                    "==" | "!=" => {
                        self.compare_values(at, &a, &b, l, r);
                        if l.text == "user.roles" {
                            self.role(at, &b)
                        }
                        if r.text == "user.roles" {
                            self.role(at, &a)
                        }
                        Bool
                    }
                    "&&" | "||" => {
                        self.need(at, l, &a, &Bool);
                        self.need(at, r, &b, &Bool);
                        Bool
                    }
                    _ => {
                        let order = matches!(op.as_str(), "<" | ">" | "<=" | ">=");
                        if (op == "+" || order) && a.text() && b.text() {
                            return if order { Bool } else { Text };
                        }
                        if matches!((&a, &b), (Unknown | Null, _) | (_, Unknown | Null)) {
                            return if order { Bool } else { Unknown };
                        }
                        self.need(at, l, &a, &Num);
                        self.need(at, r, &b, &Num);
                        if !Num.accepts(&a) || !Num.accepts(&b) {
                            return Unknown;
                        }
                        if order {
                            Bool
                        } else {
                            Num
                        }
                    }
                }
            }
            Kind::Call(n, args) => self.call(en, at, n, args),
        }
    }
    fn role(&mut self, at: &str, t: &Ty) {
        if let Literal(v) = t {
            if !v.is_empty()
                && v != "connector"
                && self.c["roles"].is_object()
                && self.c["roles"].get(v).is_none()
            {
                self.add(
                    at,
                    "role",
                    v,
                    format!(
                        "Role `{v}` is undefined. Choose a name from `roles` or define it there."
                    ),
                )
            }
        }
    }
    fn call(&mut self, en: &str, at: &str, n: &str, args: &[Expr]) -> Ty {
        let ts: Vec<_> = args.iter().map(|x| self.infer(en, x, at)).collect();
        let count = args.len();
        // Fixed arities are also enforced by the parser. Keep the
        // variadic calls and normalised lookup argument lists here.
        if !basewright_expr::FUNCTIONS.contains(&n) && !basewright_expr::LOOKUPS.contains(&n) {
            return Unknown;
        }
        let arity = match n {
            "now" | "today" => 0..=0,
            "round" | "round_exact" => 1..=2,
            "working_days" => 2..=5,
            "coalesce" => 0..=usize::MAX,
            "min" | "max" => 1..=usize::MAX,
            "if" | "labelled" | "unique_code" | "count" => 3..=3,
            "round_ratio" => 4..=4,
            "find" => 3..=4,
            "first" => 5..=6,
            "step_value" | "starts_with" | "contains" | "matches" | "days_between"
            | "hours_between" | "add_days" | "add_hours" | "date" => 2..=2,
            _ => 1..=1,
        };
        if !arity.contains(&count) {
            let (lo, hi) = (*arity.start(), *arity.end());
            let need = if lo == hi {
                lo.to_string()
            } else if hi == usize::MAX {
                format!("at least {lo}")
            } else {
                format!("{lo} to {hi}")
            };
            self.add(
                at,
                "arity",
                &format!("{n}:{count}"),
                format!("`{n}` has {count} arguments. Give {need}."),
            );
            return Unknown;
        }
        let arg = |i: usize| match ts.get(i) {
            Some(Literal(x)) => x.as_str(),
            _ => "",
        };
        // Argument expressions have already been checked. Only errors in
        // this call's operands invalidate its declared result.
        let before = self.out.len();
        let expect = |s: &mut Self, i: usize, t: Ty| {
            if let (Some(expr), Some(actual)) = (args.get(i), ts.get(i)) {
                s.need(at, expr, actual, &t);
            }
        };
        let array = || List(Box::new(Unknown));
        let result = match n {
            "if" => {
                expect(self, 0, Bool);
                common(ts.into_iter().skip(1))
            }
            "coalesce" => common(ts.into_iter()),
            "today" => Date,
            "now" => DateTime,
            "find" | "count" | "first" => {
                let (entity, key) = (arg(0), arg(1));
                let ty = self.field(entity, key);
                let (Some(matched), Some(actual)) = (args.get(2), ts.get(2)) else {
                    return Unknown;
                };
                let value = match actual {
                    List(item) => item.as_ref(),
                    other => other,
                };
                // Finder selects numeric comparison only for number and
                // money. All other known columns use string comparison.
                let matcher = match ty {
                    Num => Num,
                    Unknown => Unknown,
                    _ => Text,
                };
                if matches!(value, Bool) || !matcher.accepts(value) {
                    let target = matcher.label();
                    let actual = value.label();
                    self.add(
                        at,"lookup",&format!("{entity}.{key}:{target}:{actual}"),
                        format!("`{entity}.{key}` matches {target} and `{}` supplies {actual}. Use {target} or a list of matching values.", matched.text),
                    );
                }
                if let Kind::List(items) = &matched.kind {
                    for item in items {
                        if let Kind::Lit(v) = &item.kind {
                            self.option(at, &ty, &literal(v), &format!("{entity}.{key}"));
                        }
                    }
                } else {
                    self.option(at, &ty, value, &format!("{entity}.{key}"));
                }
                if n == "first" && !arg(4).is_empty() {
                    let outer = std::mem::take(&mut self.vars);
                    self.expr(
                        entity,
                        &Value::String(arg(4).into()),
                        &format!("{at}.first.where"),
                        Bool,
                    );
                    self.vars = outer;
                }
                if n == "count" {
                    Num
                } else {
                    let k = arg(if n == "first" { 5 } else { 3 });
                    if k.is_empty() {
                        Record(entity.into())
                    } else {
                        self.field(entity, k)
                    }
                }
            }
            "unique_code" => {
                expect(self, 2, Num);
                Text
            }
            "date" => {
                expect(self, 0, Text);
                expect(self, 1, Text);
                if let Some(Kind::Lit(Value::String(pattern))) = args.get(1).map(|x| &x.kind) {
                    if !basewright_expr::time::has_date_token(pattern) {
                        self.add(at,"format",pattern,format!("`{pattern}` prints fixed text. Use a format such as `'D MMM YYYY'` because times already use the workspace time zone."))
                    }
                }
                Text
            }
            "days_between" | "hours_between" | "working_days" => {
                expect(self, 0, Text);
                expect(self, 1, Text);
                for (i, (arg, t)) in args.iter().zip(&ts).enumerate().skip(2) {
                    if let List(inner) = t {
                        self.need(at, arg, inner, &Text);
                    } else {
                        expect(self, i, Text)
                    }
                }
                Num
            }
            "add_days" | "add_hours" => {
                expect(self, 0, Text);
                expect(self, 1, Num);
                if n == "add_hours" {
                    DateTime
                } else {
                    match ts.first() {
                        Some(Date) => Date,
                        Some(DateTime) => DateTime,
                        _ => Text,
                    }
                }
            }
            "round_ratio" => {
                for i in 0..3 {
                    expect(self, i, Num)
                }
                expect(self, 3, Text);
                Num
            }
            "step_value" => {
                if ts.first() != Some(&Num) {
                    expect(self, 0, Text)
                }
                expect(self, 1, array());
                Unknown
            }
            "min" | "max" | "abs" | "round" | "round_exact" => {
                if matches!(n, "min" | "max") {
                    let dates: Vec<_> = args
                        .iter()
                        .zip(&ts)
                        .filter_map(|(arg, ty)| {
                            let item = match ty {
                                List(inner) => inner.as_ref(),
                                _ => ty,
                            };
                            matches!(item, Date | DateTime).then(|| format!("`{}`", arg.text))
                        })
                        .collect();
                    if !dates.is_empty() {
                        let fix = match (args, ts.as_slice()) {
                            ([a, b], [Date | DateTime, Date | DateTime]) => {
                                let op = if n == "max" { ">" } else { "<" };
                                let (x, y) = (&a.text, &b.text);
                                format!("Use `if({x} {op} {y}, {x}, {y})`.")
                            }
                            _ => "Compare two dates at a time with `if`.".into(),
                        };
                        let names = dates.join(", ");
                        self.add(
                            at,
                            "operand",
                            &format!("{n}:{names}"),
                            format!("`{n}` works only on numbers. The date arguments are {names}. {fix}"),
                        );
                        return Unknown;
                    }
                    if let ([List(inner)], [arg]) = (ts.as_slice(), args) {
                        self.need(at, arg, inner, &Num);
                        return if Num.accepts(inner) { Num } else { Unknown };
                    }
                }
                for i in 0..count {
                    expect(self, i, Num)
                }
                Num
            }
            "len" => {
                if !matches!(ts.first(), Some(List(_) | File)) {
                    expect(self, 0, Text)
                }
                Num
            }
            "contains" if matches!(ts.first(), Some(List(_))) => {
                if args.first().is_some_and(|x| x.text == "user.roles") {
                    if let Some(role) = ts.get(1) {
                        self.role(at, role)
                    }
                }
                Bool
            }
            "contains" | "starts_with" | "matches" => {
                expect(self, 0, Text);
                if ts.first() != Some(&Unknown) || n != "contains" {
                    expect(self, 1, Text)
                }
                Bool
            }
            "labelled" => {
                expect(self, 0, Text);
                expect(self, 1, Text);
                expect(self, 2, array());
                Text
            }
            "is_email" => Bool,
            "addresses" => {
                expect(self, 0, Text);
                List(Box::new(Text))
            }
            "trim" | "lower" | "upper" | "domain" => {
                expect(self, 0, Text);
                Text
            }
            _ => Unknown,
        };
        if self.out.len() != before {
            Unknown
        } else {
            result
        }
    }
}
