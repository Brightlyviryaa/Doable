import { ExternalLink, Github } from "lucide-react";

interface Project {
  title: string;
  description: string;
  tags: string[];
  liveUrl: string;
  githubUrl: string;
  gradient: string;
}

const PROJECTS: Project[] = [
  {
    title: "TaskFlow",
    description: "Project management tool with kanban boards, timeline views, and real-time collaboration for distributed teams.",
    tags: ["React", "TypeScript", "Supabase", "Tailwind CSS"],
    liveUrl: "#",
    githubUrl: "#",
    gradient: "from-violet-500 to-purple-600",
  },
  {
    title: "CryptoTracker",
    description: "Real-time cryptocurrency dashboard with portfolio tracking, price alerts, and historical charts.",
    tags: ["Next.js", "Chart.js", "WebSocket", "PostgreSQL"],
    liveUrl: "#",
    githubUrl: "#",
    gradient: "from-emerald-500 to-teal-600",
  },
  {
    title: "RecipeBook",
    description: "Social recipe platform with ingredient scaling, meal planning, and nutritional information.",
    tags: ["React", "Node.js", "MongoDB", "Cloudinary"],
    liveUrl: "#",
    githubUrl: "#",
    gradient: "from-orange-500 to-amber-600",
  },
  {
    title: "DevBlog",
    description: "Markdown-powered technical blog with syntax highlighting, RSS feed, and full-text search.",
    tags: ["Astro", "MDX", "Shiki", "Tailwind CSS"],
    liveUrl: "#",
    githubUrl: "#",
    gradient: "from-blue-500 to-cyan-600",
  },
];

export const Projects = () => (
  <section id="projects" className="container mx-auto max-w-5xl px-4 py-24">
    <div className="mb-12">
      <h2 className="text-3xl font-bold tracking-tight">Featured Projects</h2>
      <p className="text-muted-foreground mt-2">A selection of my recent work.</p>
    </div>
    <div className="grid gap-6 md:grid-cols-2">
      {PROJECTS.map((project) => (
        <div key={project.title} className="group rounded-lg border bg-card overflow-hidden transition-shadow hover:shadow-md">
          <div className={`h-40 bg-gradient-to-br ${project.gradient} flex items-center justify-center`}>
            <span className="text-2xl font-bold text-white/80">
              {project.title.charAt(0)}
            </span>
          </div>
          <div className="p-5 space-y-3">
            <h3 className="text-lg font-semibold">{project.title}</h3>
            <p className="text-sm text-muted-foreground line-clamp-2">
              {project.description}
            </p>
            <div className="flex flex-wrap gap-1.5">
              {project.tags.map((tag) => (
                <span key={tag} className="rounded-full bg-secondary px-2.5 py-0.5 text-xs font-medium">
                  {tag}
                </span>
              ))}
            </div>
            <div className="flex items-center gap-3 pt-1">
              <a href={project.liveUrl} className="inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline">
                <ExternalLink className="h-3 w-3" /> Live Demo
              </a>
              <a href={project.githubUrl} className="inline-flex items-center gap-1 text-xs font-medium text-muted-foreground hover:text-foreground">
                <Github className="h-3 w-3" /> Source
              </a>
            </div>
          </div>
        </div>
      ))}
    </div>
  </section>
);
