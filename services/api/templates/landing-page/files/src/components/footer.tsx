const LINKS = {
  Product: [["Features", "#features"], ["Pricing", "#pricing"], ["Changelog", "#"]],
  Company: [["About", "#"], ["Blog", "#"], ["Careers", "#"]],
  Legal: [["Privacy", "#"], ["Terms", "#"]],
};

export const Footer = () => (
  <footer className="border-t">
    <div className="container mx-auto max-w-6xl px-4 py-12">
      <div className="grid gap-8 md:grid-cols-4">
        <div className="space-y-3">
          <span className="text-lg font-bold">Brand</span>
          <p className="text-sm text-muted-foreground">The modern platform for building and shipping software.</p>
        </div>
        {Object.entries(LINKS).map(([title, items]) => (
          <div key={title} className="space-y-3">
            <h4 className="text-sm font-semibold">{title}</h4>
            <ul className="space-y-2 text-sm text-muted-foreground">
              {items.map(([label, href]) => (
                <li key={label}><a href={href} className="hover:text-foreground transition-colors">{label}</a></li>
              ))}
            </ul>
          </div>
        ))}
      </div>
      <div className="mt-12 border-t pt-8 text-center text-sm text-muted-foreground">
        &copy; {new Date().getFullYear()} Brand. All rights reserved.
      </div>
    </div>
  </footer>
);
