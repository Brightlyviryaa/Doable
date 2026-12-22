//! What new projects can start as. The files are in `services/api/templates`,
//! where Node reads them too.

use std::{collections::BTreeMap, sync::LazyLock};

use serde_json::Value;

/// All files, with the id of the template at the start of their names.
static FILES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/templates.rs"));

static ALL: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../services/api/templates/index.json")).expect("a list of templates")
});

const PAGE: &str = include_str!("../../../services/api/templates/preview.html");

#[derive(Clone, Copy)]
pub struct Template(&'static Value);

pub fn all() -> impl Iterator<Item = Template> {
    ALL.iter().map(Template)
}

pub fn find(id: &str) -> Option<Template> {
    all().find(|template| template.text("id") == id)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

impl Template {
    pub fn text(self, field: &str) -> &'static str {
        self.0[field].as_str().unwrap_or_default()
    }

    pub fn tags(self) -> &'static Value {
        &self.0["tags"]
    }

    /// The files in one of the folders of a template, by name.
    fn folder(id: &'static str, folder: &'static str) -> impl Iterator<Item = (&'static str, &'static str)> {
        FILES.iter().filter_map(move |(name, content)| {
            let name = name.strip_prefix(id)?.strip_prefix('/')?.strip_prefix(folder)?.strip_prefix('/')?;
            // Git would read it here.
            Some((if name == "_gitignore" { ".gitignore" } else { name }, *content))
        })
    }

    /// Those of the template it is based on, unless it has its own.
    pub fn files(self) -> BTreeMap<&'static str, &'static str> {
        [self.text("base"), self.text("id")].into_iter().flat_map(|id| Self::folder(id, "files")).collect()
    }

    /// What the AI is told about a project made from it.
    pub fn context(self) -> BTreeMap<&'static str, &'static str> {
        Self::folder(self.text("id"), "context").collect()
    }

    /// A page that shows what it looks like.
    pub fn preview(self) -> String {
        let name = escape(self.text("name"));
        let own = format!("{}/preview.html", self.text("id"));
        let body = match FILES.iter().find(|(file, _)| *file == own) {
            Some((_, body)) => (*body).to_owned(),
            None => format!(
                r#"
  <div class="min-h-screen flex items-center justify-center">
    <div class="text-center">
      <h1 class="text-3xl font-bold mb-3">{name}</h1>
      <p class="text-gray-500 max-w-md">{}</p>
    </div>
  </div>"#,
                escape(self.text("description"))
            ),
        };
        PAGE.replace("{{name}}", &name).replace("{{body}}", &body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_whole() {
        for template in all() {
            let (id, files) = (template.text("id"), template.files());
            let page = if template.text("framework_id") == "nextjs-app" { "app/page.tsx" } else { "index.html" };
            assert!(files.contains_key("package.json") && files.contains_key(page), "{id}");
            serde_json::from_str::<Value>(files["package.json"]).unwrap();
            assert!(template.preview().contains(template.text("name").split(' ').next().unwrap()), "{id}");
        }
        assert!(find("nextjs-todo-app").unwrap().files().contains_key(".gitignore"));
        assert!(find("blog").unwrap().context().contains_key("identity.md"));
        assert!(find("").is_none());
    }
}
