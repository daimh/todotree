use super::{Format, ROOT, Status, TodoError, todo::Todo};
use libc::{STDOUT_FILENO, TIOCGWINSZ, ioctl, winsize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::read_to_string;
use std::path::Path;
use std::rc::Rc;

/// A tree of todos
pub struct Tree {
    /// tree root
    root: Rc<RefCell<Todo>>,
    /// output format
    format: Format,
    /// maximum length of the three columns
    maxwidth: [usize; 3],
    /// a separator joining multiple lines of comments
    separator: String,
    /// auxilary lines before the first todo
    auxilaries: Vec<String>,
    /// no color
    no_color: bool,
    /// reverse
    reverse: bool,
}

impl fmt::Display for Tree {
    fn fmt(&self, fo: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.format == Format::Md {
            for ln in &self.auxilaries {
                writeln!(fo, "{}", ln)?;
            }
        } else if self.format == Format::Html {
            writeln!(fo, "<html><head><meta charset='utf-8'></head><body>")?;
        }
        let mut connectors: Vec<bool> = Vec::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        self.root.borrow().fmt_tree(
            fo,
            &mut connectors,
            &mut visited,
            &self.maxwidth,
            &self.format,
            self.no_color,
            self.reverse,
        )?;
        if self.format == Format::Html {
            writeln!(fo, "</body></html>")?;
        }
        Ok(())
    }
}

impl Tree {
    /// Creates a tree from a markdown file.
    pub fn new(
        inputs: &Vec<String>,
        owners: &mut BTreeMap<String, bool>,
        targets: &[String],
        term_width: usize,
        format: &str,
        hide_done: bool,
        dpth_limit: i32,
        separator: &str,
        no_color: bool,
        auto_add: bool,
        hide_comment: bool,
        hide_owner: bool,
        reverse: bool,
        sort: bool,
    ) -> Result<Self, TodoError> {
        let format_enum = match format {
            "html" => Format::Html,
            "json" => Format::Json,
            "term" => Format::Term,
            "md" => Format::Md,
            "" => Format::Term,
            _ => {
                return Err(TodoError::Input(
                    "ERR-006: Wrong parameter for -f".to_string(),
                ));
            }
        };
        if reverse && format_enum != Format::Term && format_enum != Format::Html
        {
            return Err(TodoError::Input(
                "ERR-020: '--reverse' works with Term or Html only".to_string(),
            ));
        }
        let mut screen_width: usize = 80;
        if format_enum == Format::Term && term_width == 0 {
            let mut ws = winsize {
                ws_row: 0,
                ws_col: 0,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            unsafe {
                if ioctl(STDOUT_FILENO, TIOCGWINSZ, &mut ws) != -1
                    && ws.ws_col > 0
                {
                    screen_width = ws.ws_col as usize;
                }
            }
        };
        let mut tree = Tree {
            root: Rc::new(RefCell::new(Todo::new(
                ROOT.to_string(),
                Status::Pending,
                String::new(),
                Vec::new(),
                targets.to_vec(),
                Vec::new(),
            )?)),
            format: format_enum.clone(),
            maxwidth: [0; 3],
            separator: separator.to_string(),
            auxilaries: Vec::new(),
            no_color,
            reverse,
        };
        let mut dict = BTreeMap::new();
        let mut list: Vec<String> = Vec::new();
        for mdfile in inputs {
            let suffix = match inputs.len() {
                1 => "",
                _ => &format!(
                    "@{}",
                    Path::new(mdfile).file_stem().unwrap().to_string_lossy()
                ),
            };
            tree.readmd(
                suffix,
                mdfile,
                hide_comment,
                sort,
                &mut dict,
                &mut list,
            )?;
        }
        // check dict
        if dict.is_empty() {
            return Err(TodoError::Input(
                "ERR-010: The markdown file does not have any TODO".to_string(),
            ));
        }
        // add all TODOs that have no parent to ROOT's dependencies
        if tree.root.borrow().dependencies.is_empty() {
            let mut noparent: BTreeSet<String> = dict.keys().cloned().collect();
            for todo in dict.values() {
                for dep in &todo.borrow().dependencies {
                    let dep = dep.replace("~", "");
                    noparent.remove(&dep);
                }
                if noparent.is_empty() {
                    return Err(TodoError::Input(
                        "ERR-007: Failed to find root node, as all todos \
                             are in dependency loops"
                            .to_string(),
                    ));
                }
            }
            if sort {
                list.sort();
            }
            for nm in &list {
                if noparent.contains(nm) {
                    tree.root.borrow_mut().dependencies.push(nm.clone());
                }
            }
        }
        tree.check_todos_in_dep_only(auto_add, &mut dict)?;
        Self::check_dependency_loops(&dict, targets)?;
        let mut path: BTreeSet<String> = BTreeSet::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        tree.root.borrow_mut().build_tree(
            &mut visited,
            &dict,
            &mut tree.maxwidth,
            &mut path,
            0,
            screen_width,
            hide_done,
            hide_owner,
            dpth_limit,
            &format_enum,
            owners,
        )?;
        for (owner, used) in owners.iter() {
            if !*used {
                return Err(TodoError::Input(format!(
                    "ERR-022: No such owner '{}' in the markdown file",
                    owner
                )));
            }
        }
        Ok(tree)
    }

    /// Check the selected dependency graph before depth or owner filtering.
    /// Without explicit targets, also visit components with no root.
    fn check_dependency_loops(
        dict: &BTreeMap<String, Rc<RefCell<Todo>>>,
        targets: &[String],
    ) -> Result<(), TodoError> {
        fn visit(
            name: &str,
            dict: &BTreeMap<String, Rc<RefCell<Todo>>>,
            path: &mut BTreeSet<String>,
            checked: &mut BTreeSet<String>,
        ) -> Result<(), TodoError> {
            if checked.contains(name) {
                return Ok(());
            }
            // Missing tasks are reported by build_tree, as before.
            let Some(todo) = dict.get(name) else {
                return Ok(());
            };
            if !path.insert(name.to_string()) {
                return Err(TodoError::Input(format!(
                    "ERR-002: TODOs '{:?}' has a dependency loop",
                    path
                )));
            }
            for dep in &todo.borrow().dependencies {
                visit(&dep.replace("~", ""), dict, path, checked)?;
            }
            path.remove(name);
            checked.insert(name.to_string());
            Ok(())
        }

        let mut path = BTreeSet::new();
        let mut checked = BTreeSet::new();
        if targets.is_empty() {
            for name in dict.keys() {
                visit(name, dict, &mut path, &mut checked)?;
            }
        } else {
            for name in targets {
                visit(&name.replace("~", ""), dict, &mut path, &mut checked)?;
            }
        }
        Ok(())
    }

    /// escape markdown string
    fn escape(&mut self, input: &str) -> String {
        static SPECIALS: [char; 15] = [
            '\\', '`', '*', '_', '{', '}', '[', ']', '(', ')', '#', '+', '-',
            '.', '!',
        ];
        let mut escaped = String::new();
        let mut prev_is_slash = false;
        for mut c in input.chars() {
            if c == '\t' {
                c = ' ';
            }
            if prev_is_slash {
                if !SPECIALS.contains(&c) {
                    escaped.push('\\');
                }
                escaped.push(c);
                prev_is_slash = false;
            } else if c == '\\' {
                prev_is_slash = true;
            } else {
                escaped.push(c);
            }
        }
        if prev_is_slash {
            escaped.push('\\');
        }
        escaped
    }

    /// Creates a list of todos from a markdown fie.
    fn readmd(
        &mut self,
        suffix: &str,
        mdfile: &str,
        hide_comment: bool,
        sort: bool,
        dict: &mut BTreeMap<String, Rc<RefCell<Todo>>>,
        list: &mut Vec<String>,
    ) -> Result<(), TodoError> {
        let mut name = String::new();
        let mut status = Status::Pending;
        let mut owner = String::new();
        let mut comment: Vec<String> = Vec::new();
        let mut dependencies: Vec<String> = Vec::new();
        let mut auxilaries: Vec<String> = Vec::new();
        let buffer = self.escape(&read_to_string(mdfile)?);
        for ln in buffer.lines() {
            let ln = ln.trim();
            if ln.starts_with("# ") {
                self.new_todo_if_any(
                    name,
                    status,
                    owner,
                    comment,
                    dependencies,
                    auxilaries,
                    sort,
                    dict,
                    list,
                )?;
                name = ln.get(2..).map(|x| x.trim().to_string()).ok_or_else(
                    || TodoError::Input(format!("ERR-015: TODO name '{}'", ln)),
                )?;
                if name.is_empty() || name == ROOT {
                    return Err(TodoError::Input(format!(
                        "ERR-009: '{}' is a reserved TODO name keyword",
                        ROOT
                    )));
                } else if name.contains('@') {
                    return Err(TodoError::Input(format!(
                        "ERR-017: TODO name '{}' should not contain '@'",
                        name
                    )));
                }
                status = if name.starts_with("~") {
                    name = name.replace("~", "");
                    Status::Completed
                } else {
                    Status::Pending
                };
                name = format!("{}{}", name, suffix);
                owner = String::new();
                comment = Vec::new();
                dependencies = Vec::new();
                auxilaries = Vec::new();
            } else if ln.starts_with("- @ ") {
                if !owner.is_empty() {
                    return Err(TodoError::Input(
                        "ERR-008: Owner cannot be specified multiple times"
                            .to_string(),
                    ));
                }
                owner.push_str(ln.get(3..).unwrap().trim());
            } else if ln.starts_with("- % ") || ln == "- %" {
                if !hide_comment {
                    comment.push(match ln {
                        "- %" => String::new(),
                        _ => ln.get(4..).unwrap().trim_end().to_string(),
                    });
                }
            } else if ln.starts_with("- : ") {
                dependencies.append(
                    &mut ln
                        .get(3..)
                        .unwrap()
                        .split_whitespace()
                        .map(|s| {
                            if s.contains('@') {
                                s.to_string()
                            } else {
                                format!("{s}{suffix}")
                            }
                        })
                        .collect::<Vec<String>>(),
                );
                for dep in dependencies.iter() {
                    let dep = dep.replace("~", "");
                    if dep == name {
                        return Err(TodoError::Input(format!(
                            "ERR-016: TODO '{}' should not depend on itself",
                            dep
                        )));
                    }
                }
            } else {
                auxilaries.push(ln.to_string());
            }
        }
        self.new_todo_if_any(
            name,
            status,
            owner,
            comment,
            dependencies,
            auxilaries,
            sort,
            dict,
            list,
        )
    }

    /// Returns the todos that are defined in dependencies only.
    fn check_todos_in_dep_only(
        &mut self,
        auto_add: bool,
        dict: &mut BTreeMap<String, Rc<RefCell<Todo>>>,
    ) -> Result<(), TodoError> {
        let mut noparent: BTreeSet<String> = dict.keys().cloned().collect();
        let mut todoindepsonly: BTreeMap<String, (String, Todo)> =
            BTreeMap::new();
        for (key, todo) in dict.iter() {
            for dep_raw in &todo.borrow().dependencies {
                let dep_nom = dep_raw.replace("~", "").trim().to_string();
                noparent.remove(&dep_nom);
                let cur_completed = dep_raw.contains("~");
                if dict.contains_key(&dep_nom) {
                    if cur_completed {
                        return Err(TodoError::Input(format!(
                            "ERR-011: TODO '{}' has its own '# ' line, \
                                 then it should not have '~' in '{}'s \
                                 dependencies list.",
                            dep_nom, key
                        )));
                    }
                    continue;
                }
                match todoindepsonly.get(&dep_nom) {
                    Some(parent_todo) => {
                        let prv_completed =
                            parent_todo.1.status == Status::Completed;
                        if prv_completed != cur_completed {
                            return Err(TodoError::Input(format!(
                                "ERR-012: TODO '{}' has a dependency \
                                     '~{}', but todo '{}' has a dependency \
                                     '{}'.",
                                key, dep_nom, parent_todo.0, dep_nom
                            )));
                        }
                    }
                    None => {
                        if auto_add {
                            let dep_status = if dep_raw.starts_with("~") {
                                Status::Completed
                            } else {
                                Status::Pending
                            };
                            todoindepsonly.insert(
                                dep_nom.clone(),
                                (
                                    key.to_string(),
                                    Todo::new(
                                        dep_nom,
                                        dep_status,
                                        String::new(),
                                        Vec::new(),
                                        Vec::new(),
                                        Vec::new(),
                                    )?,
                                ),
                            );
                        }
                    }
                }
            }
        }
        for (k, v) in todoindepsonly {
            dict.insert(k, Rc::new(RefCell::new(v.1)));
        }
        Ok(())
    }

    /// Creates todo
    ///
    /// When readmd reads the second todo or reaches the markdown file end.
    fn new_todo_if_any(
        &mut self,
        name: String,
        status: Status,
        owner: String,
        comment: Vec<String>,
        mut dependencies: Vec<String>,
        auxilaries: Vec<String>,
        sort: bool,
        dict: &mut BTreeMap<String, Rc<RefCell<Todo>>>,
        list: &mut Vec<String>,
    ) -> Result<(), TodoError> {
        if name.is_empty() {
            self.auxilaries = auxilaries;
            if owner.is_empty() && comment.is_empty() && dependencies.is_empty()
            {
                return Ok(());
            } else {
                return Err(TodoError::Input(
                    "ERR-013: Missing '# [TODO]' before '- @', '- :', \
                         or '-  %' in the todotree markdown file."
                        .to_string(),
                ));
            }
        }
        let comt: Vec<String> = match self.separator.as_str() {
            "\n" => comment,
            _ => {
                vec![comment.join(self.separator.as_str()); 1]
            }
        };
        if sort {
            dependencies.sort_by_key(|p| p.replace("~", ""));
        }
        let todo =
            Todo::new(name, status, owner, comt, dependencies, auxilaries)?;
        let nm = todo.name.clone();
        if dict
            .insert(nm.clone(), Rc::new(RefCell::new(todo)))
            .is_some()
        {
            return Err(TodoError::Input(format!(
                "ERR-014: Duplicated todo name '{}'",
                nm
            )));
        }
        list.push(nm);
        Ok(())
    }
}
