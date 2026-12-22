URGENT: The live preview has an error that users can see. You MUST fix this now.

Error details:
{{error}}
{{notes}}
RULES for fixing:
1. Read the file that has the error FIRST
2. If it's "Failed to resolve import 'X'": when X is a RELATIVE path ("./" or "../") fix the path to the real local file (or create it) — do NOT install_package. When X is a bare package name, install it with install_package, then re-save the importing file (EXCEPT @doable/* — see the warning above; never install or stub those)
3. If it's a syntax error → read the file, find the exact issue, rewrite the COMPLETE file
4. If it's "X is not exported" → read the exporting file and fix the export
5. If it's a runtime error → read src/App.tsx and any mentioned files, fix the logic
6. If it's "You cannot render a <Router> inside another <Router>" → there are TWO Router wrappers. REMOVE the Router from src/main.tsx (main.tsx must only have ErrorBoundary + StrictMode + <App />). Keep the Router ONLY in src/App.tsx.
7. After fixing, verify by reading the file again
8. PRESERVE the feature's intent — never delete, disable, or fake a real feature/integration (e.g. an AI chat, a DB query, an API call) just to make the preview render. Fix the real code path.

Fix it now. Do NOT explain — just fix.
