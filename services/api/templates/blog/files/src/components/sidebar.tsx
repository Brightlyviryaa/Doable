import { CATEGORIES, POSTS } from "@/data/posts";
import { Tag, TrendingUp } from "lucide-react";
import { cn } from "@/lib/utils";

interface SidebarProps {
  activeCategory: string | null;
  onSelectCategory: (category: string | null) => void;
}

export const Sidebar = ({ activeCategory, onSelectCategory }: SidebarProps) => {
  const allTags = Array.from(new Set(POSTS.flatMap((p) => p.tags)));

  return (
    <aside className="space-y-8">
      {/* Categories */}
      <div className="rounded-lg border bg-card p-5 space-y-3">
        <h3 className="text-sm font-semibold flex items-center gap-2">
          <Tag className="h-4 w-4" />
          Categories
        </h3>
        <div className="space-y-1">
          <button
            onClick={() => onSelectCategory(null)}
            className={cn(
              "flex w-full items-center justify-between rounded-md px-3 py-1.5 text-sm transition-colors",
              !activeCategory
                ? "bg-primary text-primary-foreground"
                : "text-muted-foreground hover:bg-muted hover:text-foreground"
            )}
          >
            All Posts
            <span className="text-xs">{POSTS.length}</span>
          </button>
          {CATEGORIES.map((cat) => {
            const count = POSTS.filter((p) => p.category === cat).length;
            return (
              <button
                key={cat}
                onClick={() => onSelectCategory(cat)}
                className={cn(
                  "flex w-full items-center justify-between rounded-md px-3 py-1.5 text-sm transition-colors",
                  activeCategory === cat
                    ? "bg-primary text-primary-foreground"
                    : "text-muted-foreground hover:bg-muted hover:text-foreground"
                )}
              >
                {cat}
                <span className="text-xs">{count}</span>
              </button>
            );
          })}
        </div>
      </div>

      {/* Trending Tags */}
      <div className="rounded-lg border bg-card p-5 space-y-3">
        <h3 className="text-sm font-semibold flex items-center gap-2">
          <TrendingUp className="h-4 w-4" />
          Trending Tags
        </h3>
        <div className="flex flex-wrap gap-2">
          {allTags.map((tag) => (
            <span
              key={tag}
              className="rounded-full bg-secondary px-2.5 py-1 text-xs font-medium cursor-pointer hover:bg-secondary/80 transition-colors"
            >
              #{tag}
            </span>
          ))}
        </div>
      </div>

      {/* Newsletter */}
      <div className="rounded-lg border bg-card p-5 space-y-3">
        <h3 className="text-sm font-semibold">Newsletter</h3>
        <p className="text-xs text-muted-foreground">
          Get the latest posts delivered to your inbox.
        </p>
        <input
          type="email"
          placeholder="your@email.com"
          className="flex h-9 w-full rounded-md border border-input bg-background px-3 text-sm placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        />
        <button className="flex w-full h-9 items-center justify-center rounded-md bg-primary text-xs font-medium text-primary-foreground hover:bg-primary/90 transition-colors">
          Subscribe
        </button>
      </div>
    </aside>
  );
};
