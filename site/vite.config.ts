import { defineConfig } from "vite";
import solid from "vite-plugin-solid";
import tailwindcss from "@tailwindcss/vite";
import { viteSingleFile } from "vite-plugin-singlefile";

const isSingle = process.env.SINGLE_FILE === "1";

export default defineConfig({
  base: "./",
  plugins: [
    solid(),
    tailwindcss(),
    ...(isSingle ? [viteSingleFile()] : []),
  ],
  build: {
    target: "es2022",
    outDir: isSingle ? "dist-single" : "dist",
    assetsInlineLimit: isSingle ? 100000000 : 4096,
  },
});
