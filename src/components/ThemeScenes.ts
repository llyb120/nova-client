import { lazyTheme } from "../themeAssets";

export const Shinjuku = lazyTheme("Shinjuku", () => import("./shinjuku/Shinjuku"));
export const FateHome = lazyTheme("FateHome", () => import("./fate/FateHome"));
export const FateHeader = lazyTheme("FateHeader", () => import("./fate/FateHeader"));
