//! Parse the complete source tree, including inactive feature and test branches.
//! Never use line numbers as exception identities.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
};

use proc_macro2::Span;
use quote::ToTokens;
use syn::{
    visit::{self, Visit},
    Attribute, Item, UseTree,
};

pub type Files = BTreeMap<String, String>;

pub fn working_tree(root: &Path) -> Files {
    fn add(root: &Path, dir: &Path, files: &mut Files) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                add(root, &path, files)
            } else if path.extension().is_some_and(|e| e == "rs") {
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/");
                files.insert(name, fs::read_to_string(path).unwrap());
            }
        }
    }
    let mut files = Files::new();
    for dir in ["src", "tests"] {
        add(root, &root.join(dir), &mut files);
    }
    files.insert(
        "build.rs".into(),
        fs::read_to_string(root.join("build.rs")).unwrap(),
    );
    files
}

// Read the reviewed tree without a checkout or any execution of its code.
pub fn reviewed_tree(commit: &str) -> Files {
    assert!(
        commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected a full git commit"
    );
    let list = Command::new("git")
        .args([
            "ls-tree",
            "-r",
            "--name-only",
            commit,
            "--",
            "src",
            "tests",
            "build.rs",
        ])
        .output()
        .unwrap();
    assert!(list.status.success(), "missing architecture base {commit}");
    let mut git = Command::new("git")
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = git.stdin.take().unwrap();
    let mut output = BufReader::new(git.stdout.take().unwrap());
    let mut files = Files::new();
    for path in String::from_utf8(list.stdout)
        .unwrap()
        .lines()
        .filter(|p| p.ends_with(".rs"))
    {
        writeln!(input, "{commit}:{path}").unwrap();
        let mut header = String::new();
        output.read_line(&mut header).unwrap();
        let length: usize = header.split_whitespace().nth(2).unwrap().parse().unwrap();
        let mut bytes = vec![0; length + 1];
        output.read_exact(&mut bytes).unwrap();
        bytes.pop();
        files.insert(path.to_owned(), String::from_utf8(bytes).unwrap());
    }
    drop(input);
    assert!(git.wait().unwrap().success());
    files
}

#[derive(Default)]
pub struct Index {
    pub modules: BTreeSet<String>,
    pub owners: BTreeMap<String, Vec<String>>,
    pub files: BTreeMap<String, (String, String)>,
    pub uses: Vec<Reference>,
    aliases: BTreeMap<String, String>,
    globs: BTreeMap<String, Vec<String>>,
    declarations: BTreeSet<String>,
    fields: BTreeMap<String, String>,
}

pub struct Reference {
    pub module: String,
    pub caller: String,
    pub file: String,
    pub line: usize,
    pub config: String,
    pub path: String,
}

fn join(module: &str, name: &str) -> String {
    if module.is_empty() {
        name.into()
    } else {
        format!("{module}::{name}")
    }
}

fn receiver_type(ty: &syn::Type) -> Option<String> {
    let ty = match ty {
        syn::Type::Reference(r) => return receiver_type(&r.elem),
        syn::Type::Paren(p) => return receiver_type(&p.elem),
        syn::Type::Path(p) => p,
        _ => return None,
    };
    let last = ty.path.segments.last()?;
    if matches!(last.ident.to_string().as_str(), "Arc" | "Box" | "Rc") {
        if let syn::PathArguments::AngleBracketed(args) = &last.arguments {
            if let Some(syn::GenericArgument::Type(t)) = args.args.first() {
                return receiver_type(t);
            }
        }
    }
    Some(path_name(&ty.path))
}

fn path_name(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

fn absolute(module: &str, path: &str) -> String {
    let mut base = module;
    let mut rest = path;
    if rest == "crate" {
        return String::new();
    }
    if let Some(name) = rest.strip_prefix("crate::") {
        return name.into();
    }
    while let Some(name) = rest.strip_prefix("super::") {
        base = base.rsplit_once("::").map_or("", |(p, _)| p);
        rest = name;
    }
    if rest == "super" {
        return base.rsplit_once("::").map_or("", |(p, _)| p).to_string();
    }
    if rest == "self" {
        return base.into();
    }
    join(base, rest.strip_prefix("self::").unwrap_or(rest))
}

impl Index {
    fn glob(&self, module: &str, name: &str) -> Option<String> {
        self.globs
            .get(module)?
            .iter()
            .map(|m| join(m, name))
            .find(|key| {
                self.aliases.contains_key(key)
                    || self.declarations.contains(key)
                    || self.modules.contains(key)
            })
    }

    pub fn parse(files: &Files) -> Self {
        let mut index = Index::default();
        for (name, file) in [
            ("", "src/main.rs"),
            ("build_script", "build.rs"),
            ("recovery_smoke", "tests/recovery_smoke.rs"),
        ] {
            Walker {
                files,
                index: &mut index,
                module: name.into(),
                file: file.into(),
                caller: "module".into(),
                receivers: BTreeMap::new(),
                config: if name == "recovery_smoke" {
                    "test".into()
                } else {
                    "default".into()
                },
            }
            .read();
        }
        let missing: Vec<_> = files
            .keys()
            .filter(|p| !index.files.contains_key(*p))
            .collect();
        assert!(missing.is_empty(), "unmapped Rust sources: {missing:?}");
        index
    }

    // Follow module aliases and re-exports at each prefix, including the
    // binary's convenience aliases and imports inherited via super::*.
    pub fn resolve(&self, r: &Reference) -> Option<String> {
        // Direct self.field.method() calls have no path expression in syn.
        // Follow the declared field type even when the impl is in a submodule.
        if let Some(call) = r.path.strip_prefix("self.") {
            let (field, method) = call.split_once("::")?;
            let ty = r.caller.split([':', '<']).next()?;
            let homes = self.owners.get(ty)?;
            let home = if homes.len() == 1 {
                &homes[0]
            } else {
                &r.module
            };
            let key = join(&join(home, ty), field);
            let declared = self.fields.get(&key)?;
            return self.resolve(&Reference {
                module: home.clone(),
                caller: ty.into(),
                file: String::new(),
                line: r.line,
                config: r.config.clone(),
                path: join(declared, method),
            });
        }
        let mut path = absolute(&r.module, &r.path);
        let first = r.path.split("::").next().unwrap();
        let explicit = matches!(first, "crate" | "super" | "self");
        if !explicit {
            let local = join(&r.module, first);
            let scoped = join(&join(&r.module, &r.caller), first);
            if self.aliases.contains_key(&scoped) {
                path = join(&join(&r.module, &r.caller), &r.path);
            } else if self
                .owners
                .get(first)
                .is_some_and(|homes| homes.contains(&r.module))
            {
                return Some(path);
            } else if !self.modules.contains(&local) && !self.aliases.contains_key(&local) {
                if let Some(target) = self.glob(&r.module, first) {
                    path = format!("{target}{}", &r.path[first.len()..]);
                } else if matches!(
                    first,
                    "windows_sys" | "windows" | "winreg" | "cpui" | "cpui_test" | "rfd"
                ) {
                    return Some(r.path.clone());
                } else {
                    return None;
                }
            }
        }
        let mut resolved = String::new();
        let mut rest = path;
        let mut seen = BTreeSet::new();
        loop {
            let (first, tail) = rest.split_once("::").unwrap_or((&rest, ""));
            let parent = resolved;
            resolved = join(&parent, first);
            let target = self.aliases.get(&resolved).cloned().or_else(|| {
                if self.declarations.contains(&resolved) || self.modules.contains(&resolved) {
                    None
                } else {
                    self.glob(&parent, first)
                }
            });
            if let Some(target) = target {
                if !seen.insert(resolved.clone()) {
                    return None;
                }
                rest = if tail.is_empty() {
                    target
                } else {
                    join(&target, tail)
                };
                resolved.clear();
            } else if tail.is_empty() {
                return Some(resolved);
            } else {
                rest = tail.into();
            }
        }
    }
}

struct Walker<'a> {
    files: &'a Files,
    index: &'a mut Index,
    module: String,
    file: String,
    caller: String,
    receivers: BTreeMap<String, String>,
    config: String,
}

impl Walker<'_> {
    fn receiver_path(&self, expr: &syn::Expr) -> Option<String> {
        use syn::Expr;
        match expr {
            Expr::Reference(r) => self.receiver_path(&r.expr),
            Expr::Paren(p) => self.receiver_path(&p.expr),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => self.receiver_path(&u.expr),
            Expr::MethodCall(call) if call.method == "clone" && call.args.is_empty() => {
                self.receiver_path(&call.receiver)
            }
            Expr::Call(call) if call.args.len() == 1 => {
                let Expr::Path(func) = call.func.as_ref() else {
                    return None;
                };
                let mut path = func.path.segments.iter().rev();
                if path.next()?.ident == "clone"
                    && matches!(
                        path.next()?.ident.to_string().as_str(),
                        "Arc" | "Rc" | "Clone"
                    )
                {
                    self.receiver_path(call.args.first()?)
                } else {
                    None
                }
            }
            Expr::Path(p) => self
                .receivers
                .get(&p.path.get_ident()?.to_string())
                .cloned(),
            Expr::Field(f) if matches!(f.base.as_ref(), Expr::Path(p) if p.path.is_ident("self")) => {
                match &f.member {
                    syn::Member::Named(name) => Some(format!("self.{name}")),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn scope(&mut self, visit: impl FnOnce(&mut Self)) {
        let outer = self.receivers.clone();
        visit(self);
        self.receivers = outer;
    }

    fn method(&mut self, attrs: &[Attribute], sig: &syn::Signature, block: Option<&syn::Block>) {
        let old = self.config.clone();
        let caller = self.caller.clone();
        self.configure(attrs);
        self.caller = join(&caller, &sig.ident.to_string());
        self.scope(|s| {
            s.visit_signature(sig);
            if let Some(body) = block {
                s.visit_block(body);
            }
        });
        self.config = old;
        self.caller = caller;
    }

    fn read(&mut self) {
        let src = self
            .files
            .get(&self.file)
            .unwrap_or_else(|| panic!("missing module {}", self.file));
        self.index.files.insert(
            self.file.clone(),
            (self.module.clone(), self.config.clone()),
        );
        self.index.modules.insert(self.module.clone());
        let file = syn::parse_file(src).unwrap_or_else(|e| panic!("{}: {e}", self.file));
        self.configure(&file.attrs);
        self.visit_file(&file);
    }

    fn collect(&mut self, path: String, span: Span) {
        self.index.uses.push(Reference {
            module: self.module.clone(),
            caller: self.caller.clone(),
            file: self.file.clone(),
            line: span.start().line,
            config: self.config.clone(),
            path,
        });
    }

    fn import(&mut self, prefix: &str, tree: &UseTree) {
        let (source, alias, span) = match tree {
            UseTree::Path(p) => return self.import(&join(prefix, &p.ident.to_string()), &p.tree),
            UseTree::Group(g) => {
                for i in &g.items {
                    self.import(prefix, i)
                }
                return;
            }
            UseTree::Name(n) => (n.ident.to_string(), n.ident.to_string(), n.ident.span()),
            UseTree::Rename(n) => (n.ident.to_string(), n.rename.to_string(), n.ident.span()),
            UseTree::Glob(g) => ("*".into(), "*".into(), g.star_token.span),
        };
        let path = if source == "self" || source == "*" {
            prefix.into()
        } else {
            join(prefix, &source)
        };
        let target = if matches!(
            path.split("::").next(),
            Some(
                "windows_sys"
                    | "windows"
                    | "winreg"
                    | "cpui"
                    | "cpui_test"
                    | "rfd"
                    | "std"
                    | "core"
            )
        ) {
            path.clone()
        } else {
            absolute(&self.module, &path)
        };
        if alias == "*" {
            self.index
                .globs
                .entry(self.module.clone())
                .or_default()
                .push(target);
        } else {
            let alias = if alias == "self" {
                path.split("::").last().unwrap()
            } else {
                &alias
            };
            let scope = if self.caller == "module" {
                self.module.clone()
            } else {
                join(&self.module, &self.caller)
            };
            let key = join(&scope, alias);
            if key != target {
                if let Some(previous) = self.index.aliases.insert(key.clone(), target.clone()) {
                    assert_eq!(
                        previous, target,
                        "ambiguous import {key}, use distinct aliases across configurations"
                    );
                }
            }
        }
        self.collect(path, span);
    }

    fn configure(&mut self, attrs: &[Attribute]) {
        for a in attrs.iter().filter(|a| a.path().is_ident("cfg")) {
            let text = a
                .meta
                .require_list()
                .unwrap()
                .tokens
                .to_string()
                .replace([' ', '"'], "");
            if text == "not(miri)" || self.config.split('+').any(|c| c == text) {
                continue;
            }
            self.config = if self.config == "default" {
                text
            } else {
                format!("{}+{text}", self.config)
            };
        }
    }
}

impl<'ast> Visit<'ast> for Walker<'_> {
    fn visit_item(&mut self, i: &'ast Item) {
        let (attrs, name) = match i {
            Item::Mod(x) => (&x.attrs, None),
            Item::Use(x) => (&x.attrs, None),
            Item::Fn(x) => (&x.attrs, Some(x.sig.ident.to_string())),
            Item::Struct(x) => (&x.attrs, Some(x.ident.to_string())),
            Item::Enum(x) => (&x.attrs, Some(x.ident.to_string())),
            Item::Type(x) => (&x.attrs, Some(x.ident.to_string())),
            Item::Trait(x) => (&x.attrs, Some(x.ident.to_string())),
            Item::Impl(x) => (
                &x.attrs,
                Some(x.self_ty.to_token_stream().to_string().replace(' ', "")),
            ),
            Item::Const(x) => (&x.attrs, Some(x.ident.to_string())),
            Item::Static(x) => (&x.attrs, Some(x.ident.to_string())),
            _ => return visit::visit_item(self, i),
        };
        let old = self.config.clone();
        let caller = self.caller.clone();
        self.configure(attrs);
        if let Some(name) = name {
            if self.caller == "module" && !matches!(i, Item::Impl(_)) {
                self.index.declarations.insert(join(&self.module, &name));
            }
            if matches!(i, Item::Struct(_) | Item::Enum(_) | Item::Type(_)) {
                self.index
                    .owners
                    .entry(name.clone())
                    .or_default()
                    .push(self.module.clone());
            }
            self.caller = name;
        }
        // A nested function cannot capture a parameter from its enclosing function.
        let outer = std::mem::take(&mut self.receivers);
        visit::visit_item(self, i);
        self.receivers = outer;
        self.config = old;
        self.caller = caller;
    }

    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        let module = join(&self.module, &m.ident.to_string());
        self.index.modules.insert(module.clone());
        let mut child = Walker {
            files: self.files,
            index: self.index,
            module,
            file: self.file.clone(),
            config: self.config.clone(),
            caller: "module".into(),
            receivers: BTreeMap::new(),
        };
        if let Some((_, body)) = &m.content {
            for item in body {
                child.visit_item(item)
            }
        } else {
            child.file = format!("src/{}.rs", child.module.replace("::", "/"));
            if let Some(attr) = m.attrs.iter().find(|a| a.path().is_ident("path")) {
                let syn::Meta::NameValue(value) = &attr.meta else {
                    panic!("invalid path on {}", m.ident)
                };
                let syn::Expr::Lit(lit) = &value.value else {
                    panic!("expected literal module path")
                };
                let syn::Lit::Str(s) = &lit.lit else {
                    panic!("expected string module path")
                };
                child.file = Path::new(&self.file)
                    .parent()
                    .unwrap()
                    .join(s.value())
                    .to_str()
                    .unwrap()
                    .replace('\\', "/");
                assert!(
                    self.files.contains_key(&child.file),
                    "unmapped explicit module path {}",
                    child.file
                );
            }
            if !self.files.contains_key(&child.file) {
                child.file = format!("src/{}/mod.rs", child.module.replace("::", "/"));
            }
            child.read();
        }
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        self.method(&f.attrs, &f.sig, Some(&f.block));
    }
    fn visit_trait_item_fn(&mut self, f: &'ast syn::TraitItemFn) {
        self.method(&f.attrs, &f.sig, f.default.as_ref());
    }
    fn visit_item_use(&mut self, i: &'ast syn::ItemUse) {
        self.import("", &i.tree)
    }
    // pub(crate) and pub(super) specify visibility, not imports.
    fn visit_visibility(&mut self, _: &'ast syn::Visibility) {}
    fn visit_field(&mut self, field: &'ast syn::Field) {
        let old = self.config.clone();
        self.configure(&field.attrs);
        if let (Some(name), Some(ty)) = (&field.ident, receiver_type(&field.ty)) {
            self.index.fields.insert(
                join(&join(&self.module, &self.caller), &name.to_string()),
                ty,
            );
        }
        visit::visit_field(self, field);
        self.config = old;
    }
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if let Some(name) = self.receiver_path(&call.receiver) {
            self.collect(join(&name, &call.method.to_string()), call.method.span());
        }
        visit::visit_expr_method_call(self, call);
    }
    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.scope(|s| visit::visit_block(s, block));
    }
    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        self.receivers.remove(&pat.ident.to_string());
        visit::visit_pat_ident(self, pat);
    }
    fn visit_pat_type(&mut self, pat: &'ast syn::PatType) {
        let old = self.config.clone();
        self.configure(&pat.attrs);
        visit::visit_pat_type(self, pat);
        if let (syn::Pat::Ident(name), Some(ty)) = (pat.pat.as_ref(), receiver_type(&pat.ty)) {
            self.receivers.insert(name.ident.to_string(), ty);
        }
        self.config = old;
    }
    fn visit_local(&mut self, local: &'ast syn::Local) {
        let old = self.config.clone();
        self.configure(&local.attrs);
        // The initializer can use the binding it is about to shadow.
        let alias = local.init.as_ref().and_then(|init| {
            self.visit_local_init(init);
            self.receiver_path(&init.expr)
        });
        self.visit_pat(&local.pat);
        let pat = match &local.pat {
            syn::Pat::Type(typed) => typed.pat.as_ref(),
            pat => pat,
        };
        if let (syn::Pat::Ident(name), Some(path)) = (pat, alias) {
            self.receivers.entry(name.ident.to_string()).or_insert(path);
        }
        self.config = old;
    }
    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let old = self.config.clone();
        self.configure(&arm.attrs);
        self.scope(|s| visit::visit_arm(s, arm));
        self.config = old;
    }
    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        let old = self.config.clone();
        match expr {
            syn::Expr::Block(x) => self.configure(&x.attrs),
            syn::Expr::If(x) => self.configure(&x.attrs),
            syn::Expr::Call(x) => self.configure(&x.attrs),
            syn::Expr::MethodCall(x) => self.configure(&x.attrs),
            syn::Expr::Return(x) => self.configure(&x.attrs),
            syn::Expr::Match(x) => self.configure(&x.attrs),
            _ => (),
        }
        match expr {
            syn::Expr::Closure(_) | syn::Expr::While(_) => {
                self.scope(|s| visit::visit_expr(s, expr))
            }
            syn::Expr::ForLoop(x) => {
                self.visit_expr(&x.expr);
                self.scope(|s| {
                    s.visit_pat(&x.pat);
                    s.visit_block(&x.body);
                });
            }
            syn::Expr::Let(x) => {
                self.visit_expr(&x.expr);
                self.visit_pat(&x.pat);
            }
            syn::Expr::If(x) => {
                self.scope(|s| {
                    s.visit_expr(&x.cond);
                    s.visit_block(&x.then_branch);
                });
                if let Some((_, branch)) = &x.else_branch {
                    self.visit_expr(branch);
                }
            }
            _ => visit::visit_expr(self, expr),
        }
        self.config = old;
    }
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        // Handle ordinary expression arguments (assertions, formatting, etc.).
        // Custom macro languages are outside this source-level analysis.
        self.visit_path(&mac.path);
        if let Ok(args) = mac.parse_body_with(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
        ) {
            for arg in args {
                self.visit_expr(&arg);
            }
        }
    }
    fn visit_attribute(&mut self, _: &'ast Attribute) {}
    fn visit_path(&mut self, p: &'ast syn::Path) {
        if let Some(first) = p.segments.first() {
            self.collect(path_name(p), first.ident.span());
        }
        visit::visit_path(self, p);
    }
}
