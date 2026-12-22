import { PortfolioNav } from "@/components/portfolio-nav";
import { Hero } from "@/components/hero";
import { Projects } from "@/components/projects";
import { Skills } from "@/components/skills";
import { Contact } from "@/components/contact";
import { Footer } from "@/components/footer";

export default function App() {
  return (
    <div className="min-h-screen bg-background">
      <PortfolioNav />
      <Hero />
      <Projects />
      <Skills />
      <Contact />
      <Footer />
    </div>
  );
}
