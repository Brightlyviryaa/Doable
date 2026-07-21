//! Keeps server-side config files safe.
//!
//! Tools such as Vite execute their config, so a project that can write
//! `vite.config.ts` can run code outside the browser. Locking writes a known
//! safe config and removes the other names the tool would also pick up.

use std::{io, path::Path};

use indexmap::IndexMap;
use serde_json::json;
use tokio::fs;

use crate::{
    Tracer,
    types::{AuditKind, AuditSink, VaultError, audit},
};

pub const DEFAULT_FRAMEWORK: &str = "vite-react";

/// Safe configs for one framework.
struct TemplateSet {
    framework: &'static str,
    /// File name and safe content.
    templates: &'static [(&'static str, &'static str)],
    /// Other names the framework accepts, removed when locking.
    variants: &'static [&'static str],
}

const VITE: &str = r#"import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
});
"#;

const POSTCSS: &str = "export default {
  plugins: {
    tailwindcss: {},
    autoprefixer: {},
  },
};
";

const TAILWIND: &str = r#"/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{js,ts,jsx,tsx}"],
  theme: { extend: {} },
  plugins: [],
};
"#;

const VITE_VARIANTS: [&str; 3] = ["vite.config.js", "vite.config.mjs", "vite.config.cjs"];
const POSTCSS_VARIANTS: [&str; 7] = [
    "postcss.config.mjs",
    "postcss.config.cjs",
    "postcss.config.ts",
    ".postcssrc.js",
    ".postcssrc.cjs",
    ".postcssrc.mjs",
    ".postcssrc",
];
const TAILWIND_VARIANTS: [&str; 3] = [
    "tailwind.config.js",
    "tailwind.config.cjs",
    "tailwind.config.mjs",
];

const SETS: [TemplateSet; 5] = [
    TemplateSet {
        framework: DEFAULT_FRAMEWORK,
        templates: &[
            ("vite.config.ts", VITE),
            ("postcss.config.js", POSTCSS),
            ("tailwind.config.ts", TAILWIND),
        ],
        variants: &[
            "vite.config.js",
            "vite.config.mjs",
            "vite.config.cjs",
            "postcss.config.mjs",
            "postcss.config.cjs",
            "postcss.config.ts",
            ".postcssrc.js",
            ".postcssrc.cjs",
            ".postcssrc.mjs",
            ".postcssrc",
            "tailwind.config.js",
            "tailwind.config.cjs",
            "tailwind.config.mjs",
        ],
    },
    TemplateSet {
        framework: "nextjs-app",
        templates: &[
            (
                "next.config.ts",
                r#"import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  output: "standalone",
};

export default nextConfig;
"#,
            ),
            (
                "postcss.config.js",
                r#"export default {
  plugins: {
    "@tailwindcss/postcss": {},
  },
};
"#,
            ),
        ],
        variants: &[
            "next.config.js",
            "next.config.mjs",
            "next.config.cjs",
            "postcss.config.mjs",
            "postcss.config.cjs",
            "postcss.config.ts",
            ".postcssrc.js",
            ".postcssrc.cjs",
            ".postcssrc.mjs",
            ".postcssrc",
        ],
    },
    TemplateSet {
        framework: "nuxt",
        templates: &[("nuxt.config.ts", "export default defineNuxtConfig({});\n")],
        variants: &["nuxt.config.js", "nuxt.config.mjs", "nuxt.config.cjs"],
    },
    TemplateSet {
        framework: "sveltekit",
        templates: &[
            (
                "svelte.config.js",
                r#"import adapter from "@sveltejs/adapter-node";
import { vitePreprocess } from "@sveltejs/vite-plugin-svelte";

export default {
  preprocess: vitePreprocess(),
  kit: {
    adapter: adapter(),
  },
};
"#,
            ),
            (
                "vite.config.ts",
                r#"import { defineConfig } from "vite";
import { sveltekit } from "@sveltejs/kit/vite";

export default defineConfig({
  plugins: [sveltekit()],
});
"#,
            ),
        ],
        variants: &[
            "svelte.config.ts",
            "svelte.config.mjs",
            "svelte.config.cjs",
            "vite.config.js",
            "vite.config.mjs",
            "vite.config.cjs",
        ],
    },
    TemplateSet {
        framework: "astro",
        templates: &[(
            "astro.config.mjs",
            r#"import { defineConfig } from "astro/config";

export default defineConfig({});
"#,
        )],
        variants: &["astro.config.js", "astro.config.ts", "astro.config.cjs"],
    },
];

#[derive(Clone)]
struct Template {
    canonical: String,
    variants: Vec<&'static str>,
    /// Empty means "refuse writes" without writing anything ourselves.
    content: String,
}

impl Template {
    fn new(canonical: &str, variants: &[&'static str], content: &str) -> Self {
        Self {
            canonical: canonical.into(),
            variants: variants.to_vec(),
            content: content.into(),
        }
    }
}

#[derive(Clone)]
pub struct ConfigGuard {
    templates: Vec<Template>,
    on_audit: Option<AuditSink>,
    tracer: Tracer,
}

impl Default for ConfigGuard {
    fn default() -> Self {
        Self::new(&IndexMap::new(), &[])
    }
}

impl ConfigGuard {
    /// `templates` replace or extend the built-in ones; `extra_locked` files are
    /// only protected from writes.
    pub fn new(templates: &IndexMap<String, String>, extra_locked: &[String]) -> Self {
        let mut all = vec![
            Template::new("vite.config.ts", &VITE_VARIANTS, VITE),
            Template::new("postcss.config.js", &POSTCSS_VARIANTS, POSTCSS),
            Template::new("tailwind.config.ts", &TAILWIND_VARIANTS, TAILWIND),
        ];
        for (file, content) in templates {
            match all.iter_mut().find(|t| t.canonical == *file) {
                Some(existing) => existing.content.clone_from(content),
                None => all.push(Template::new(file, &[], content)),
            }
        }
        for file in extra_locked {
            if !all.iter().any(|t| t.canonical == *file) {
                all.push(Template::new(file, &[], ""));
            }
        }
        Self {
            templates: all,
            on_audit: None,
            tracer: Tracer::default(),
        }
    }

    pub fn with_audit(mut self, sink: Option<AuditSink>) -> Self {
        self.on_audit = sink;
        self
    }

    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Removes config variants and writes the safe configs. Returns the names of
    /// the files it changed.
    ///
    /// Without a `framework` this uses the templates given to [`new`](Self::new).
    pub async fn lock(
        &self,
        project: &Path,
        framework: Option<&str>,
    ) -> Result<Vec<String>, VaultError> {
        let span = self.tracer.start(
            "vault.config_lock",
            json!({ "projectPath": project, "frameworkId": framework }),
        );
        let templates = match framework {
            Some(framework) => self.for_framework(framework)?,
            None => self.templates.clone(),
        };
        let mut modified = Vec::new();
        for template in &templates {
            for variant in &template.variants {
                // Removes a link itself, never what it points to.
                if fs::remove_file(project.join(variant)).await.is_ok() {
                    self.audit("delete_variant", variant, project);
                    modified.push((*variant).to_owned());
                }
            }
            if !template.content.is_empty() {
                replace(project, &template.canonical, &template.content).await?;
                self.audit("write_safe", &template.canonical, project);
                modified.push(template.canonical.clone());
            }
        }
        span.end(json!({ "filesModified": modified.len(), "files": modified }));
        Ok(modified)
    }

    /// Whether writing this file must be refused.
    pub fn is_locked(&self, path: &str) -> bool {
        let name = path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(path);
        let locked = self.locked_file_names().any(|locked| locked == name);
        if locked {
            self.tracer
                .start(
                    "vault.config_check",
                    json!({ "filePath": path, "file": name, "locked": true }),
                )
                .end(json!({}));
        }
        locked
    }

    pub fn locked_file_names(&self) -> impl Iterator<Item = &str> {
        self.templates
            .iter()
            .flat_map(|t| std::iter::once(t.canonical.as_str()).chain(t.variants.iter().copied()))
    }

    fn for_framework(&self, framework: &str) -> Result<Vec<Template>, VaultError> {
        let set = SETS
            .iter()
            .find(|set| set.framework == framework)
            .ok_or_else(|| {
                let known = SETS.map(|set| set.framework).join(", ");
                VaultError::UnknownFramework(framework.into(), known)
            })?;
        let mut templates: Vec<Template> = set
            .templates
            .iter()
            .enumerate()
            // The first template carries every variant so each goes once.
            .map(|(i, (file, content))| {
                Template::new(file, if i == 0 { set.variants } else { &[] }, content)
            })
            .collect();
        for extra in self.templates.iter().filter(|t| t.content.is_empty()) {
            if !templates.iter().any(|t| t.canonical == extra.canonical) {
                templates.push(extra.clone());
            }
        }
        Ok(templates)
    }

    fn audit(&self, action: &str, file: &str, project: &Path) {
        audit(
            self.on_audit.as_ref(),
            AuditKind::ConfigLock,
            json!({ "action": action, "file": file, "projectPath": project }),
        );
    }
}

/// Puts a new file in place of whatever has this name. The project controls its
/// own directory, so writing through an existing link could reach any file we
/// can write.
async fn replace(project: &Path, name: &str, content: &str) -> io::Result<()> {
    let mut suffix = [0; 8];
    getrandom::fill(&mut suffix).map_err(io::Error::other)?;
    let temp = project.join(format!(".{name}.{}.tmp", hex::encode(suffix)));
    let written = async {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .await?;
        tokio::io::AsyncWriteExt::write_all(&mut file, content.as_bytes()).await?;
        tokio::io::AsyncWriteExt::flush(&mut file).await?;
        fs::rename(&temp, project.join(name)).await
    }
    .await;
    if written.is_err() {
        let _ = fs::remove_file(&temp).await;
    }
    written
}
