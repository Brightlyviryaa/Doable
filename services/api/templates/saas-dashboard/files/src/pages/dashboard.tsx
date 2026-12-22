import { StatCard } from "@/components/stat-card";
import { Users, CreditCard, Activity, TrendingUp } from "lucide-react";

const STATS = [
  { title: "Total Users", value: "2,420", change: "+12%", icon: Users },
  { title: "Revenue", value: "$45,231", change: "+20.1%", icon: CreditCard },
  { title: "Active Now", value: "573", change: "+4.3%", icon: Activity },
  { title: "Growth Rate", value: "8.2%", change: "+2.1%", icon: TrendingUp },
];

export const DashboardPage = () => {
  return (
    <div className="space-y-8">
      <div>
        <h1 className="text-3xl font-bold tracking-tight">Dashboard</h1>
        <p className="text-muted-foreground">Overview of your application metrics.</p>
      </div>

      <div className="grid gap-4 md:grid-cols-2 lg:grid-cols-4">
        {STATS.map((stat) => (
          <StatCard key={stat.title} {...stat} />
        ))}
      </div>

      <div className="rounded-lg border bg-card p-6">
        <h2 className="text-lg font-semibold mb-4">Recent Activity</h2>
        <p className="text-sm text-muted-foreground">
          Activity feed will appear here. Connect your data source to see real metrics.
        </p>
      </div>
    </div>
  );
};
