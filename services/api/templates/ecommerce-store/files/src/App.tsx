import { useState } from "react";
import { Navbar } from "@/components/navbar";
import { ProductGrid } from "@/components/product-grid";
import { Cart } from "@/components/cart";
import { Checkout } from "@/components/checkout";
import type { CartItem, Product } from "@/types";

const PRODUCTS: Product[] = [
  { id: "1", name: "Classic White T-Shirt", price: 29.99, image: "", category: "Clothing", description: "Premium cotton crew-neck tee. Comfortable fit for everyday wear.", rating: 4.5, reviews: 128 },
  { id: "2", name: "Wireless Headphones", price: 89.99, image: "", category: "Electronics", description: "Active noise cancellation with 30-hour battery life.", rating: 4.8, reviews: 256 },
  { id: "3", name: "Leather Wallet", price: 49.99, image: "", category: "Accessories", description: "Genuine leather bifold with RFID blocking technology.", rating: 4.3, reviews: 89 },
  { id: "4", name: "Running Shoes", price: 119.99, image: "", category: "Footwear", description: "Lightweight mesh upper with responsive cushioning.", rating: 4.7, reviews: 312 },
  { id: "5", name: "Ceramic Mug Set", price: 34.99, image: "", category: "Home", description: "Set of 4 handcrafted mugs in earthy tones.", rating: 4.6, reviews: 67 },
  { id: "6", name: "Backpack", price: 79.99, image: "", category: "Accessories", description: "Water-resistant with padded laptop compartment.", rating: 4.4, reviews: 198 },
];

export default function App() {
  const [cart, setCart] = useState<CartItem[]>([]);
  const [cartOpen, setCartOpen] = useState(false);
  const [checkoutOpen, setCheckoutOpen] = useState(false);

  const addToCart = (product: Product) => {
    setCart((prev) => {
      const existing = prev.find((item) => item.product.id === product.id);
      if (existing) {
        return prev.map((item) =>
          item.product.id === product.id
            ? { ...item, quantity: item.quantity + 1 }
            : item
        );
      }
      return [...prev, { product, quantity: 1 }];
    });
  };

  const updateQuantity = (productId: string, quantity: number) => {
    if (quantity <= 0) {
      setCart((prev) => prev.filter((item) => item.product.id !== productId));
    } else {
      setCart((prev) =>
        prev.map((item) =>
          item.product.id === productId ? { ...item, quantity } : item
        )
      );
    }
  };

  const cartCount = cart.reduce((sum, item) => sum + item.quantity, 0);
  const cartTotal = cart.reduce(
    (sum, item) => sum + item.product.price * item.quantity,
    0
  );

  return (
    <div className="min-h-screen bg-background">
      <Navbar
        cartCount={cartCount}
        onCartClick={() => setCartOpen(true)}
      />
      <main className="container mx-auto max-w-6xl px-4 py-8">
        <div className="mb-8">
          <h1 className="text-3xl font-bold tracking-tight">Our Products</h1>
          <p className="text-muted-foreground mt-1">
            Discover our curated collection of premium goods.
          </p>
        </div>
        <ProductGrid products={PRODUCTS} onAddToCart={addToCart} />
      </main>

      {cartOpen && (
        <Cart
          items={cart}
          total={cartTotal}
          onUpdateQuantity={updateQuantity}
          onClose={() => setCartOpen(false)}
          onCheckout={() => {
            setCartOpen(false);
            setCheckoutOpen(true);
          }}
        />
      )}

      {checkoutOpen && (
        <Checkout
          items={cart}
          total={cartTotal}
          onClose={() => setCheckoutOpen(false)}
          onComplete={() => {
            setCart([]);
            setCheckoutOpen(false);
          }}
        />
      )}
    </div>
  );
}
