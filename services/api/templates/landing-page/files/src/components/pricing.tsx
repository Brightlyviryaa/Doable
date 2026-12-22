import { Check } from "lucide-react";
import { cn } from "@/lib/utils";

const PLANS = [
  { name: "Starter", price: "$0", period: "forever", description: "Perfect for side projects", features: ["3 projects", "1 team member", "Community support", "1GB storage"], cta: "Start Free", highlighted: false },
  { name: "Pro", price: "$29", period: "/month", description: "For growing teams", features: ["Unlimited projects", "10 team members", "Priority support", "50GB storage", "Custom domains", "Analytics"], cta: "Start Trial", highlighted: true },
  { name: "Enterprise", price: "Custom", period: "", description: "For large organizations", features: ["Everything in Pro", "Unlimited members", "SSO & SAML", "99.99% SLA", "Dedicated support", "On-premise option"], cta: "Contact Sales", highlighted: false },
];

export const Pricing = () => {
  return (
    <section id="pricing" className="container mx-auto max-w-6xl px-4 py-24">
      <div className="text-center mb-16">
        <h2 className="text-3xl font-bold tracking-tight sm:text-4xl">
          Simple, transparent pricing
        </h2>
        <p className="mt-4 text-lg text-muted-foreground">
          No hidden fees. Upgrade or downgrade at any time.
        </p>
      </div>
      <div className="grid gap-8 md:grid-cols-3">
        {PLANS.map((plan) => (
          <div
            key={plan.name}
            className={cn(
              "rounded-lg border bg-card p-8 space-y-6",
              plan.highlighted && "border-primary shadow-lg ring-1 ring-primary"
            )}
          >
            <div>
              <h3 className="text-lg font-semibold">{plan.name}</h3>
              <p className="text-sm text-muted-foreground mt-1">{plan.description}</p>
            </div>
            <div className="flex items-baseline gap-1">
              <span className="text-4xl font-bold">{plan.price}</span>
              <span className="text-muted-foreground">{plan.period}</span>
            </div>
            <ul className="space-y-3">
              {plan.features.map((feature) => (
                <li key={feature} className="flex items-center gap-2 text-sm">
                  <Check className="h-4 w-4 text-primary shrink-0" />
                  {feature}
                </li>
              ))}
            </ul>
            <button
              className={cn(
                "flex w-full h-10 items-center justify-center rounded-md text-sm font-medium transition-colors",
                plan.highlighted
                  ? "bg-primary text-primary-foreground hover:bg-primary/90"
                  : "border border-input bg-background hover:bg-accent hover:text-accent-foreground"
              )}
            >
              {plan.cta}
            </button>
          </div>
        ))}
      </div>
    </section>
  );
};
