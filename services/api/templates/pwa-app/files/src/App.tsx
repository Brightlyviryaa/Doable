import { useState } from "react";
import { InstallPrompt } from "@/components/InstallPrompt";
import { OfflineIndicator } from "@/components/OfflineIndicator";
import { PWAStatus } from "@/components/PWAStatus";
import { Smartphone, Wifi, WifiOff, Download, Zap, Shield, Globe } from "lucide-react";

export default function App() {
  return (
    <div className="min-h-screen bg-gradient-to-br from-indigo-50 via-white to-purple-50 dark:from-neutral-950 dark:via-neutral-900 dark:to-indigo-950">
      <OfflineIndicator />
      <InstallPrompt />

      {/* Header */}
      <header className="border-b border-neutral-200/60 dark:border-neutral-800 bg-white/80 dark:bg-neutral-900/80 backdrop-blur-xl sticky top-0 z-40">
        <div className="max-w-5xl mx-auto px-4 sm:px-6 h-16 flex items-center justify-between">
          <div className="flex items-center gap-3">
            <div className="w-9 h-9 rounded-xl bg-gradient-to-br from-indigo-500 to-purple-600 flex items-center justify-center shadow-lg shadow-indigo-500/20">
              <Zap className="w-5 h-5 text-white" />
            </div>
            <h1 className="text-lg font-semibold text-neutral-900 dark:text-white">My App</h1>
          </div>
          <PWAStatus />
        </div>
      </header>

      {/* Hero */}
      <main className="max-w-5xl mx-auto px-4 sm:px-6 py-12 sm:py-20">
        <div className="text-center space-y-6 mb-16">
          <div className="inline-flex items-center gap-2 px-3 py-1.5 rounded-full bg-indigo-50 dark:bg-indigo-950/50 border border-indigo-100 dark:border-indigo-900">
            <Smartphone className="w-3.5 h-3.5 text-indigo-600 dark:text-indigo-400" />
            <span className="text-xs font-medium text-indigo-700 dark:text-indigo-300">Installable Progressive Web App</span>
          </div>
          <h2 className="text-4xl sm:text-5xl font-bold tracking-tight text-neutral-900 dark:text-white">
            Works everywhere.
            <br />
            <span className="text-transparent bg-clip-text bg-gradient-to-r from-indigo-600 to-purple-600">Even offline.</span>
          </h2>
          <p className="text-lg text-neutral-600 dark:text-neutral-400 max-w-2xl mx-auto">
            This app installs on your phone, tablet, or desktop. It works without internet
            and loads instantly — just like a native app.
          </p>
        </div>

        {/* Feature cards */}
        <div className="grid sm:grid-cols-3 gap-6">
          <FeatureCard
            icon={<Download className="w-6 h-6" />}
            title="Install on Any Device"
            description="Add to your home screen on iOS, Android, or desktop. No app store needed."
            color="indigo"
          />
          <FeatureCard
            icon={<WifiOff className="w-6 h-6" />}
            title="Works Offline"
            description="Service worker caches your app shell and assets. Use it on a plane, subway, or anywhere."
            color="purple"
          />
          <FeatureCard
            icon={<Shield className="w-6 h-6" />}
            title="Fast & Secure"
            description="Loads instantly from cache. Served over HTTPS with automatic updates in the background."
            color="violet"
          />
        </div>

        {/* How it works */}
        <div className="mt-20 text-center">
          <h3 className="text-xl font-semibold text-neutral-900 dark:text-white mb-8">How it works</h3>
          <div className="grid sm:grid-cols-3 gap-8 text-left">
            <Step number={1} title="Visit the app" description="Open in any browser — Chrome, Safari, Edge, Firefox." />
            <Step number={2} title="Install it" description="Tap 'Add to Home Screen' or click Install in the address bar." />
            <Step number={3} title="Use it anywhere" description="Opens full-screen like a native app. Works offline automatically." />
          </div>
        </div>
      </main>
    </div>
  );
}

function FeatureCard({ icon, title, description, color }: {
  icon: React.ReactNode;
  title: string;
  description: string;
  color: "indigo" | "purple" | "violet";
}) {
  const colors = {
    indigo: "from-indigo-500 to-indigo-600 shadow-indigo-500/20",
    purple: "from-purple-500 to-purple-600 shadow-purple-500/20",
    violet: "from-violet-500 to-violet-600 shadow-violet-500/20",
  };

  return (
    <div className="p-6 rounded-2xl bg-white dark:bg-neutral-900 border border-neutral-200/60 dark:border-neutral-800 shadow-sm hover:shadow-md transition-shadow">
      <div className={`w-12 h-12 rounded-xl bg-gradient-to-br ${colors[color]} flex items-center justify-center text-white shadow-lg mb-4`}>
        {icon}
      </div>
      <h3 className="text-base font-semibold text-neutral-900 dark:text-white mb-2">{title}</h3>
      <p className="text-sm text-neutral-600 dark:text-neutral-400 leading-relaxed">{description}</p>
    </div>
  );
}

function Step({ number, title, description }: { number: number; title: string; description: string }) {
  return (
    <div className="flex gap-4">
      <div className="flex-shrink-0 w-8 h-8 rounded-full bg-indigo-100 dark:bg-indigo-950 flex items-center justify-center">
        <span className="text-sm font-bold text-indigo-600 dark:text-indigo-400">{number}</span>
      </div>
      <div>
        <h4 className="font-medium text-neutral-900 dark:text-white">{title}</h4>
        <p className="text-sm text-neutral-500 dark:text-neutral-400 mt-1">{description}</p>
      </div>
    </div>
  );
}
