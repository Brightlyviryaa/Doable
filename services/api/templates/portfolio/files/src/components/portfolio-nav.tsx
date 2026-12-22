export const PortfolioNav = () => (
  <header className="sticky top-0 z-40 w-full border-b bg-background/95 backdrop-blur">
    <div className="container mx-auto flex h-14 max-w-5xl items-center justify-between px-4">
      <span className="text-lg font-bold">JD</span>
      <nav className="flex items-center gap-6 text-sm">
        <a href="#projects" className="text-muted-foreground hover:text-foreground transition-colors">
          Projects
        </a>
        <a href="#skills" className="text-muted-foreground hover:text-foreground transition-colors">
          Skills
        </a>
        <a href="#contact" className="text-muted-foreground hover:text-foreground transition-colors">
          Contact
        </a>
      </nav>
    </div>
  </header>
);
