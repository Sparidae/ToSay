/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{js,ts,jsx,tsx}"],
  theme: {
    extend: {
      colors: {
        notion: {
          bg: "#FFFFFF",
          sidebar: "#F7F7F5",
          hover: "#EFEFED",
          border: "#E9E9E7",
          ink: "#37352F",
          muted: "#787774",
          subtle: "#9B9A97",
          blue: "#2383E2",
          green: "#0F7B6C",
          amber: "#D9730D",
          red: "#E03E3E",
        },
      },
      fontFamily: {
        sans: [
          "Inter",
          "Segoe UI Variable",
          "Segoe UI",
          "Microsoft YaHei UI",
          "-apple-system",
          "BlinkMacSystemFont",
          "sans-serif",
        ],
        mono: [
          "JetBrains Mono",
          "Cascadia Code",
          "Consolas",
          "ui-monospace",
          "monospace",
        ],
      },
    },
  },
  plugins: [],
};
