import { Zap, Shield, Globe, Layers, Code, Sparkles } from "lucide-react";

const FEATURES = [
  { icon: Zap, title: "Lightning Fast", description: "Optimized for speed. Sub-100ms response times." },
  { icon: Shield, title: "Secure by Default", description: "Enterprise-grade security with SOC2 compliance." },
  { icon: Globe, title: "Global Scale", description: "Deploy to 30+ regions with automatic failover." },
  { icon: Layers, title: "Full Stack", description: "Frontend, backend, database, and hosting in one." },
  { icon: Code, title: "Developer First", description: "CLI tools, APIs, and Git integration built in." },
  { icon: Sparkles, title: "AI Powered", description: "Intelligent suggestions from your codebase." },
];

export const Features = () => (
  <section id="features" className="container mx-auto max-w-6xl px-4 py-24">
    <div className="text-center mb-16">
      <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">Everything you need to ship</h2>
      <p className="mt-4 text-lg text-muted-foreground">Powerful features that grow with your team.</p>
    </div>
    <div className="grid gap-8 md:grid-cols-2 lg:grid-cols-3">
      {FEATURES.map((f) => (
        <div key={f.title} className="rounded-lg border bg-card p-6 space-y-3">
          <f.icon className="h-8 w-8 text-primary" />
          <h3 className="text-lg font-semibold">{f.title}</h3>
          <p className="text-sm text-muted-foreground">{f.description}</p>
        </div>
      ))}
    </div>
  </section>
);
