const TESTIMONIALS = [
  { quote: "This platform cut our development time in half. We shipped our MVP in two weeks.", author: "Sarah Chen", role: "CTO, TechStart" },
  { quote: "The developer experience is unmatched. Everything just works.", author: "Marcus Johnson", role: "Lead Engineer, ScaleUp" },
  { quote: "We migrated from three different tools to this single platform.", author: "Priya Patel", role: "VP Engineering, GrowthCo" },
];

export const Testimonials = () => (
  <section id="testimonials" className="container mx-auto max-w-6xl px-4 py-24">
    <div className="text-center mb-16">
      <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">Loved by developers</h2>
      <p className="mt-4 text-lg text-muted-foreground">Join thousands of teams building with us.</p>
    </div>
    <div className="grid gap-8 md:grid-cols-3">
      {TESTIMONIALS.map((t) => (
        <div key={t.author} className="rounded-lg border bg-card p-6 space-y-4">
          <p className="text-sm leading-relaxed text-muted-foreground">&ldquo;{t.quote}&rdquo;</p>
          <div>
            <p className="text-sm font-semibold">{t.author}</p>
            <p className="text-xs text-muted-foreground">{t.role}</p>
          </div>
        </div>
      ))}
    </div>
  </section>
);
