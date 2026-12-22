import { Github, Linkedin, Mail, ArrowDown } from "lucide-react";

export const Hero = () => (
  <section className="container mx-auto max-w-5xl px-4 py-24 md:py-32">
    <div className="max-w-2xl space-y-6">
      <div className="flex h-20 w-20 items-center justify-center rounded-2xl bg-gradient-to-br from-violet-500 to-indigo-600 text-2xl font-bold text-white">
        JD
      </div>
      <h1 className="text-4xl font-bold tracking-tight sm:text-5xl">
        Hi, I'm <span className="text-primary">Jane Doe</span>
      </h1>
      <p className="text-lg text-muted-foreground leading-relaxed">
        Full-stack developer and designer crafting thoughtful digital experiences.
        I specialize in React, TypeScript, and modern web technologies. Currently
        available for freelance work.
      </p>
      <div className="flex items-center gap-4">
        <a href="#contact" className="inline-flex h-10 items-center justify-center rounded-md bg-primary px-6 text-sm font-medium text-primary-foreground hover:bg-primary/90 transition-colors">
          Get in Touch
        </a>
        <a href="#projects" className="inline-flex h-10 items-center justify-center rounded-md border border-input px-6 text-sm font-medium hover:bg-accent transition-colors">
          View Work
        </a>
      </div>
      <div className="flex items-center gap-3 pt-2">
        <a href="#" className="flex h-9 w-9 items-center justify-center rounded-lg text-muted-foreground hover:bg-muted hover:text-foreground transition-colors">
          <Github className="h-5 w-5" />
        </a>
        <a href="#" className="flex h-9 w-9 items-center justify-center rounded-lg text-muted-foreground hover:bg-muted hover:text-foreground transition-colors">
          <Linkedin className="h-5 w-5" />
        </a>
        <a href="#" className="flex h-9 w-9 items-center justify-center rounded-lg text-muted-foreground hover:bg-muted hover:text-foreground transition-colors">
          <Mail className="h-5 w-5" />
        </a>
      </div>
    </div>
  </section>
);
