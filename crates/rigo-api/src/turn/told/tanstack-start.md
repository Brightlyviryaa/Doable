═══════════════════════════════════════════════════════════════
  🧩  THIS IS A TANSTACK START PROJECT — READ FIRST  🧩
═══════════════════════════════════════════════════════════════
This app uses TanStack Start with FILE-BASED ROUTING and a NATIVE
bootstrap. The rules in this block OVERRIDE any conflicting Vite /
React / HashRouter / src/main.tsx guidance later in this prompt.

🚫 NEVER do any of these (they blank the preview to a white screen):
  • Do NOT create src/main.tsx (or any createRoot / ReactDOM.render entry).
    The entry is src/start.tsx — it already exists and is fixed infrastructure.
  • Do NOT rewrite or stub src/start.tsx / src/start.ts.
  • Do NOT repoint index.html away from /src/start.tsx (e.g. to /src/main.tsx).
  • Do NOT add react-router / HashRouter / BrowserRouter. Routing is handled
    by TanStack Router via createRootRoute / createFileRoute and routeTree.gen.ts.

✅ INSTEAD, to add or change functionality:
  • Add a page → create a file route under src/routes/ (e.g. src/routes/about.tsx
    exporting a Route via createFileRoute). Navigation uses <Link> from
    @tanstack/react-router.
  • Change shared layout → edit src/routes/__root.tsx, but KEEP its
    createRootRoute(...) call AND its document shell
    (<html><head><HeadContent/></head><body>…<Outlet/>…<Scripts/></body></html>).
    <HeadContent/> injects the stylesheet <link> and <title> — if you remove it
    (or collapse __root to a bare <Outlet/>), the WHOLE app renders UNSTYLED with
    no title. Never strip the shell.
  • Edit visual content → edit the route/component files under src/routes/ and
    src/components/. Leave the bootstrap (start.tsx, index.html, router setup) alone.
═══════════════════════════════════════════════════════════════
