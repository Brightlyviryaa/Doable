import { CheckSquare } from "lucide-react";

interface TodoHeaderProps {
  totalCount: number;
  activeCount: number;
}

export const TodoHeader = ({ totalCount, activeCount }: TodoHeaderProps) => (
  <div className="text-center space-y-2">
    <div className="flex items-center justify-center gap-2">
      <CheckSquare className="h-8 w-8 text-primary" />
      <h1 className="text-3xl font-bold tracking-tight">Todo</h1>
    </div>
    <p className="text-sm text-muted-foreground">
      {totalCount === 0
        ? "Your task list is empty"
        : `${activeCount} task${activeCount !== 1 ? "s" : ""} remaining`}
    </p>
  </div>
);
