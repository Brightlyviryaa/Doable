import { BookOpen } from "lucide-react";

interface BlogHeaderProps {
  onLogoClick: () => void;
}

export const BlogHeader = ({ onLogoClick }: BlogHeaderProps) => (
  <header className="sticky top-0 z-40 w-full border-b bg-background/95 backdrop-blur">
    <div className="container mx-auto flex h-14 max-w-6xl items-center justify-between px-4">
      <button
        onClick={onLogoClick}
        className="flex items-center gap-2 text-lg font-bold hover:opacity-80 transition-opacity"
      >
        <BookOpen className="h-5 w-5" />
        Blog
      </button>
      <nav className="flex items-center gap-4 text-sm">
        <a href="#" className="text-muted-foreground hover:text-foreground transition-colors">
          About
        </a>
        <a href="#" className="text-muted-foreground hover:text-foreground transition-colors">
          Newsletter
        </a>
      </nav>
    </div>
  </header>
);
