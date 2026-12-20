import adapter from "@sveltejs/adapter-static";
import { sveltekit } from "@sveltejs/kit/vite";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [
    sveltekit({
      adapter: adapter({
        pages: "dist",
        assets: "dist",
        fallback: "200.html",
        precompress: false,
        strict: true,
      }),
    }),
  ],
  server: {
    proxy: {
      "/api/v2": "http://127.0.0.1:2790",
    },
  },
});
