export const AnalyticsPage = () => {
  return (
    <div className="space-y-8">
      <div>
        <h1 className="text-3xl font-bold tracking-tight">Analytics</h1>
        <p className="text-muted-foreground">Track usage, performance, and trends.</p>
      </div>

      <div className="grid gap-4 md:grid-cols-2">
        <div className="rounded-lg border bg-card p-6 h-64 flex items-center justify-center">
          <p className="text-muted-foreground">Chart placeholder — Users over time</p>
        </div>
        <div className="rounded-lg border bg-card p-6 h-64 flex items-center justify-center">
          <p className="text-muted-foreground">Chart placeholder — Revenue breakdown</p>
        </div>
      </div>
    </div>
  );
};
