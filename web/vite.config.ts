import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "vite"
import solid from "vite-plugin-solid"

export default defineConfig({
  plugins: [solid(), tailwindcss()],
  server: { host: "127.0.0.1" },
  // The gateway's existing passkey entry point imports start() from /app.js.
  build: {
    assetsInlineLimit: 0,
    rolldownOptions: {
      input: "src/app.tsx",
      preserveEntrySignatures: "strict",
      output: {
        entryFileNames: "app.js",
        assetFileNames: ({ names }) =>
          names[0]?.endsWith(".woff2")
            ? "geist.woff2"
            : names[0]?.endsWith(".png")
              ? "mark.png"
              : "style[extname]",
      },
    },
  },
})
