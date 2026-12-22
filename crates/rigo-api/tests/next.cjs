// Stands in for Next.js in the tests: `build` makes a small server, or none.
const { existsSync, mkdirSync, readFileSync, writeFileSync } = require("node:fs");

if (process.argv[2] !== "build") process.exit(2);
const version = JSON.stringify(readFileSync("version", "utf8"));
mkdirSync(".next/standalone", { recursive: true });
mkdirSync(".next/static", { recursive: true });
writeFileSync(".next/static/a.css", "");
writeFileSync(".next/standalone/server.js", existsSync("silent") ? "console.error('it is broken'); process.exit(1)" : `
  process.title = "next-server";
  require("node:http").createServer((request, response) => {
    if (request.url === "/end") process.exit(1);
    const { HOME, PATH, ...env } = process.env;
    response.end(JSON.stringify({ version: ${version}, env, user: process.getuid(), folder: process.cwd() }));
  }).listen(Number(process.env.PORT), process.env.HOSTNAME, () => console.log("listening"));`);
