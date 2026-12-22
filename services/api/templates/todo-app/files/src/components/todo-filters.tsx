import { cn } from "@/lib/utils";
import type { TodoFilter } from "@/types";

interface TodoFiltersProps {
  filter: TodoFilter;
  onFilterChange: (filter: TodoFilter) => void;
  activeCount: number;
  completedCount: number;
  totalCount: number;
  onClearCompleted: () => void;
}

const FILTERS: { key: TodoFilter; label: string }[] = [
  { key: "all", label: "All" },
  { key: "active", label: "Active" },
  { key: "completed", label: "Done" },
];

export const TodoFilters = ({
  filter,
  onFilterChange,
  activeCount,
  completedCount,
  totalCount,
  onClearCompleted,
}: TodoFiltersProps) => {
  if (totalCount === 0) return null;

  return (
    <div className="flex items-center justify-between">
      <div className="flex items-center gap-1 rounded-lg border bg-card p-0.5">
        {FILTERS.map((f) => (
          <button
            key={f.key}
            onClick={() => onFilterChange(f.key)}
            className={cn(
              "rounded-md px-3 py-1 text-xs font-medium transition-colors",
              filter === f.key
                ? "bg-primary text-primary-foreground"
                : "text-muted-foreground hover:text-foreground"
            )}
          >
            {f.label}
            <span className="ml-1 text-[10px] opacity-70">
              {f.key === "all"
                ? totalCount
                : f.key === "active"
                  ? activeCount
                  : completedCount}
            </span>
          </button>
        ))}
      </div>

      {completedCount > 0 && (
        <button
          onClick={onClearCompleted}
          className="text-xs text-muted-foreground hover:text-destructive transition-colors"
        >
          Clear completed
        </button>
      )}
    </div>
  );
};
