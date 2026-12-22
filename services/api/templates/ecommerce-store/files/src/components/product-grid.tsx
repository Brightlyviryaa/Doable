import { Star, ShoppingCart } from "lucide-react";
import type { Product } from "@/types";

interface ProductGridProps {
  products: Product[];
  onAddToCart: (product: Product) => void;
}

export const ProductGrid = ({ products, onAddToCart }: ProductGridProps) => (
  <div className="grid gap-6 sm:grid-cols-2 lg:grid-cols-3">
    {products.map((product) => (
      <div
        key={product.id}
        className="group rounded-lg border bg-card overflow-hidden transition-shadow hover:shadow-md"
      >
        <div className="relative h-48 bg-muted flex items-center justify-center">
          <span className="text-4xl text-muted-foreground/30">
            {product.category.charAt(0)}
          </span>
          <span className="absolute top-2 left-2 rounded-full bg-secondary px-2 py-0.5 text-xs font-medium">
            {product.category}
          </span>
        </div>
        <div className="p-4 space-y-3">
          <div>
            <h3 className="text-sm font-semibold">{product.name}</h3>
            <p className="text-xs text-muted-foreground mt-1 line-clamp-2">
              {product.description}
            </p>
          </div>
          <div className="flex items-center gap-1">
            <Star className="h-3.5 w-3.5 fill-amber-400 text-amber-400" />
            <span className="text-xs font-medium">{product.rating}</span>
            <span className="text-xs text-muted-foreground">
              ({product.reviews})
            </span>
          </div>
          <div className="flex items-center justify-between pt-1">
            <span className="text-lg font-bold">${product.price.toFixed(2)}</span>
            <button
              onClick={() => onAddToCart(product)}
              className="inline-flex items-center gap-1.5 rounded-md bg-primary px-3 py-1.5 text-xs font-medium text-primary-foreground hover:bg-primary/90 transition-colors"
            >
              <ShoppingCart className="h-3.5 w-3.5" />
              Add to Cart
            </button>
          </div>
        </div>
      </div>
    ))}
  </div>
);
