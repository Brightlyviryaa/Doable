import { useState } from "react";
import { Plus, Flag, Calendar } from "lucide-react";
import { cn } from "@/lib/utils";
import type { Priority } from "@/types";

interface TodoInputProps {
  onAdd: (text: string, priority: Priority, dueDate: string | null) => void;
}

const PRIORITY_COLORS: Record<Priority, string> = {
  low: "text-blue-500",
  medium: "text-amber-500",
  high: "text-red-500",
};

export const TodoInput = ({ onAdd }: TodoInputProps) => {
  const [text, setText] = useState("");
  const [priority, setPriority] = useState<Priority>("medium");
  const [dueDate, setDueDate] = useState("");
  const [expanded, setExpanded] = useState(false);

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    if (!text.trim()) return;
    onAdd(text.trim(), priority, dueDate || null);
    setText("");
    setDueDate("");
    setPriority("medium");
    setExpanded(false);
  };

  return (
    <form
      onSubmit={handleSubmit}
      className="rounded-lg border bg-card shadow-sm"
    >
      <div className="flex items-center gap-2 p-3">
        <button
          type="submit"
          disabled={!text.trim()}
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-40 transition-colors"
        >
          <Plus className="h-4 w-4" />
        </button>
        <input
          type="text"
          value={text}
          onChange={(e) => setText(e.target.value)}
          onFocus={() => setExpanded(true)}
          placeholder="Add a new task..."
          className="flex-1 bg-transparent text-sm placeholder:text-muted-foreground focus:outline-none"
        />
      </div>

      {expanded && (
        <div className="flex items-center gap-3 border-t px-3 py-2">
          {/* Priority */}
          <div className="flex items-center gap-1">
            <Flag className={cn("h-3.5 w-3.5", PRIORITY_COLORS[priority])} />
            <select
              value={priority}
              onChange={(e) => setPriority(e.target.value as Priority)}
              className="bg-transparent text-xs text-muted-foreground focus:outline-none cursor-pointer"
            >
              <option value="low">Low</option>
              <option value="medium">Medium</option>
              <option value="high">High</option>
            </select>
          </div>

          {/* Due date */}
          <div className="flex items-center gap-1">
            <Calendar className="h-3.5 w-3.5 text-muted-foreground" />
            <input
              type="date"
              value={dueDate}
              onChange={(e) => setDueDate(e.target.value)}
              className="bg-transparent text-xs text-muted-foreground focus:outline-none cursor-pointer"
            />
          </div>

          <button
            type="button"
            onClick={() => setExpanded(false)}
            className="ml-auto text-xs text-muted-foreground hover:text-foreground"
          >
            Collapse
          </button>
        </div>
      )}
    </form>
  );
};
