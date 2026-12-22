export const Hero = () => {
  return (
    <section className="container mx-auto max-w-6xl px-4 py-24 md:py-32 text-center">
      <div className="mx-auto max-w-3xl space-y-6">
        <div className="inline-flex items-center rounded-full border px-3 py-1 text-xs font-medium text-muted-foreground">
          Now in public beta
        </div>
        <h1 className="text-4xl font-bold tracking-tight sm:text-5xl md:text-6xl">
          Build something{" "}
          <span className="bg-gradient-to-r from-purple-600 to-blue-500 bg-clip-text text-transparent">
            remarkable
          </span>
        </h1>
        <p className="mx-auto max-w-2xl text-lg text-muted-foreground">
          The modern platform that helps you ship faster. Stop wrestling with infrastructure
          and start building what matters.
        </p>
        <div className="flex justify-center gap-4 pt-4">
          <button className="inline-flex h-11 items-center justify-center rounded-md bg-primary px-8 text-sm font-medium text-primary-foreground hover:bg-primary/90 transition-colors">
            Start Free Trial
          </button>
          <button className="inline-flex h-11 items-center justify-center rounded-md border border-input bg-background px-8 text-sm font-medium hover:bg-accent hover:text-accent-foreground transition-colors">
            Watch Demo
          </button>
        </div>
      </div>
    </section>
  );
};
