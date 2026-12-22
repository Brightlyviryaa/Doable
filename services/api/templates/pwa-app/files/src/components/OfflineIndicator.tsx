import { useState, useEffect } from "react";
import { WifiOff, Wifi } from "lucide-react";

export function OfflineIndicator() {
  const [isOnline, setIsOnline] = useState(navigator.onLine);
  const [showReconnected, setShowReconnected] = useState(false);

  useEffect(() => {
    const handleOnline = () => {
      setIsOnline(true);
      setShowReconnected(true);
      setTimeout(() => setShowReconnected(false), 3000);
    };
    const handleOffline = () => {
      setIsOnline(false);
      setShowReconnected(false);
    };

    window.addEventListener("online", handleOnline);
    window.addEventListener("offline", handleOffline);

    return () => {
      window.removeEventListener("online", handleOnline);
      window.removeEventListener("offline", handleOffline);
    };
  }, []);

  if (isOnline && !showReconnected) return null;

  return (
    <div className={`fixed top-0 left-0 right-0 z-50 flex items-center justify-center py-2 px-4 text-xs font-medium transition-colors ${
      isOnline
        ? "bg-emerald-500 text-white"
        : "bg-amber-500 text-white"
    }`}>
      {isOnline ? (
        <span className="flex items-center gap-1.5">
          <Wifi className="w-3.5 h-3.5" />
          Back online
        </span>
      ) : (
        <span className="flex items-center gap-1.5">
          <WifiOff className="w-3.5 h-3.5" />
          You're offline — app still works
        </span>
      )}
    </div>
  );
}
