import { Clock, ArrowRight } from "lucide-react";
import type { Post } from "@/data/posts";

interface PostListProps {
  posts: Post[];
  onSelectPost: (id: string) => void;
}

export const PostList = ({ posts, onSelectPost }: PostListProps) => (
  <div className="space-y-6">
    <h1 className="text-3xl font-bold tracking-tight">Latest Posts</h1>
    <div className="space-y-8">
      {posts.map((post) => (
        <article
          key={post.id}
          className="group cursor-pointer rounded-lg border bg-card p-6 transition-shadow hover:shadow-md"
          onClick={() => onSelectPost(post.id)}
        >
          <div className="flex items-center gap-2 text-xs text-muted-foreground mb-3">
            <span className="rounded-full bg-secondary px-2 py-0.5 font-medium">
              {post.category}
            </span>
            <span className="flex items-center gap-1">
              <Clock className="h-3 w-3" />
              {post.readTime}
            </span>
            <span>{post.date}</span>
          </div>
          <h2 className="text-xl font-semibold group-hover:text-primary transition-colors">
            {post.title}
          </h2>
          <p className="text-sm text-muted-foreground mt-2 line-clamp-2">
            {post.excerpt}
          </p>
          <div className="flex items-center justify-between mt-4">
            <div className="flex items-center gap-2">
              <div className="flex h-7 w-7 items-center justify-center rounded-full bg-muted text-xs font-semibold">
                {post.authorAvatar}
              </div>
              <span className="text-sm font-medium">{post.author}</span>
            </div>
            <span className="flex items-center gap-1 text-xs font-medium text-primary opacity-0 group-hover:opacity-100 transition-opacity">
              Read more <ArrowRight className="h-3 w-3" />
            </span>
          </div>
        </article>
      ))}
    </div>
  </div>
);
