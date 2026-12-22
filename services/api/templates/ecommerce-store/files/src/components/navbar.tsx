import { ShoppingCart } from "lucide-react";

interface NavbarProps {
  cartCount: number;
  onCartClick: () => void;
}

export const Navbar = ({ cartCount, onCartClick }: NavbarProps) => (
  <header className="sticky top-0 z-40 w-full border-b bg-background/95 backdrop-blur">
    <div className="container mx-auto flex h-14 max-w-6xl items-center justify-between px-4">
      <span className="text-xl font-bold">Store</span>
      <nav className="hidden md:flex items-center gap-6 text-sm text-muted-foreground">
        <a href="#" className="hover:text-foreground transition-colors">New Arrivals</a>
        <a href="#" className="hover:text-foreground transition-colors">Categories</a>
        <a href="#" className="hover:text-foreground transition-colors">Sale</a>
      </nav>
      <button
        onClick={onCartClick}
        className="relative flex h-9 w-9 items-center justify-center rounded-md hover:bg-muted transition-colors"
      >
        <ShoppingCart className="h-5 w-5" />
        {cartCount > 0 && (
          <span className="absolute -top-1 -right-1 flex h-5 w-5 items-center justify-center rounded-full bg-primary text-[10px] font-bold text-primary-foreground">
            {cartCount}
          </span>
        )}
      </button>
    </div>
  </header>
);
