const SKILL_GROUPS = [
  {
    title: "Frontend",
    skills: [
      { name: "React / Next.js", level: 95 },
      { name: "TypeScript", level: 90 },
      { name: "Tailwind CSS", level: 92 },
      { name: "Vue.js", level: 75 },
    ],
  },
  {
    title: "Backend",
    skills: [
      { name: "Node.js", level: 88 },
      { name: "PostgreSQL", level: 82 },
      { name: "GraphQL", level: 78 },
      { name: "Redis", level: 70 },
    ],
  },
  {
    title: "Tools & Other",
    skills: [
      { name: "Git / GitHub", level: 92 },
      { name: "Docker", level: 80 },
      { name: "Figma", level: 85 },
      { name: "AWS / Vercel", level: 78 },
    ],
  },
];

export const Skills = () => (
  <section id="skills" className="container mx-auto max-w-5xl px-4 py-24">
    <div className="mb-12">
      <h2 className="text-3xl font-bold tracking-tight">Skills & Expertise</h2>
      <p className="text-muted-foreground mt-2">
        Technologies I work with daily.
      </p>
    </div>
    <div className="grid gap-8 md:grid-cols-3">
      {SKILL_GROUPS.map((group) => (
        <div key={group.title} className="rounded-lg border bg-card p-6 space-y-4">
          <h3 className="text-sm font-semibold">{group.title}</h3>
          <div className="space-y-3">
            {group.skills.map((skill) => (
              <div key={skill.name} className="space-y-1.5">
                <div className="flex items-center justify-between text-sm">
                  <span>{skill.name}</span>
                  <span className="text-xs text-muted-foreground">{skill.level}%</span>
                </div>
                <div className="h-1.5 rounded-full bg-secondary">
                  <div
                    className="h-full rounded-full bg-primary transition-all duration-500"
                    style={{ width: `${skill.level}%` }}
                  />
                </div>
              </div>
            ))}
          </div>
        </div>
      ))}
    </div>
  </section>
);
