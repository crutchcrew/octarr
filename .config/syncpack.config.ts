import { type RcFile } from "syncpack"

export default {
  "source": ["package.json", "apps/*/package.json", "packages/*/package.json"],
  "sortFirst": [
    "name",
    "version",
    "private",
    "description",
    "license",
    "author",
    "type",
    "main",
    "module",
    "types",
    "exports",
    "files",
    "bin",
    "workspaces",
    "packageManager",
    "engines",
    "scripts",
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "optionalDependencies",
    "publishConfig"
  ],
  "semverGroups": [
    {
      "label": "Pin React and TanStack Router to a single exact version across the monorepo (Module Federation shared singletons)",
      "dependencyTypes": ["prod", "dev", "peer"],
      "dependencies": ["react", "react-dom", "@types/react", "@types/react-dom", "@tanstack/react-router"],
      "packages": ["**"],
      "range": ""
    }
  ],
  "versionGroups": [
    {
      "label": "Tooling deps intentionally tracking latest are exempt from version matching",
      "isIgnored": true,
      "specifierTypes": ["latest"]
    }
  ]
} satisfies RcFile
