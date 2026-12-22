import { useState } from "react";
import { BlogHeader } from "@/components/blog-header";
import { PostList } from "@/components/post-list";
import { PostDetail } from "@/components/post-detail";
import { Sidebar } from "@/components/sidebar";
import { POSTS } from "@/data/posts";

export default function App() {
  const [selectedPostId, setSelectedPostId] = useState<string | null>(null);
  const [activeCategory, setActiveCategory] = useState<string | null>(null);

  const selectedPost = POSTS.find((p) => p.id === selectedPostId);
  const filteredPosts = activeCategory
    ? POSTS.filter((p) => p.category === activeCategory)
    : POSTS;

  return (
    <div className="min-h-screen bg-background">
      <BlogHeader
        onLogoClick={() => {
          setSelectedPostId(null);
          setActiveCategory(null);
        }}
      />
      <div className="container mx-auto max-w-6xl px-4 py-8">
        <div className="grid gap-8 lg:grid-cols-[1fr_280px]">
          <main>
            {selectedPost ? (
              <PostDetail
                post={selectedPost}
                onBack={() => setSelectedPostId(null)}
              />
            ) : (
              <PostList
                posts={filteredPosts}
                onSelectPost={(id) => setSelectedPostId(id)}
              />
            )}
          </main>
          <Sidebar
            activeCategory={activeCategory}
            onSelectCategory={(cat) => {
              setActiveCategory(cat);
              setSelectedPostId(null);
            }}
          />
        </div>
      </div>
    </div>
  );
}
