import { describe, expect, it } from "vitest";

import { sniffImage } from "./api";
import { applyTheme, isHexColor, PRESETS, rgba, themeColors } from "./theme";

describe("couleurs du dashboard", () => {
  it("seules les couleurs #rrggbb en minuscules sont acceptees", () => {
    for (const ok of ["#000000", "#7c4dff", "#ffffff"]) expect(isHexColor(ok)).toBe(true);
    for (const bad of ["#7C4DFF", "#fff", "7c4dff", "#7c4dff00", "red", "url(x)", "#12345;", "", null, 12]) expect(isHexColor(bad)).toBe(false);
  });

  it("un theme invalide retombe sur le theme par defaut", () => {
    const def = PRESETS[0]!.colors;
    expect(themeColors(null)).toEqual(def);
    expect(themeColors({ preset: "custom", colors: ["#7c4dff"] })).toEqual(def);
    expect(themeColors({ preset: "custom", colors: ["#7c4dff", "red;}body{color:red"] })).toEqual(def);
    expect(themeColors({ preset: "neon" as never })).toEqual(def);
    expect(themeColors({ preset: "custom", colors: ["#112233", "#445566"] })).toEqual(["#112233", "#445566", "#112233", "#445566", "#112233"]);
    expect(themeColors({ preset: "ocean" })[0]).toBe("#2563eb");
  });

  it("les lueurs sont posees en proprietes CSS calculees a partir d'entiers", () => {
    expect(rgba("#112233", 0.5)).toBe("rgba(17,34,51,0.5)");
    const el = document.createElement("div");
    applyTheme(el, { preset: "custom", colors: ["#112233", "#445566"] });
    expect(el.style.getPropertyValue("--ws-glow-0")).toBe("rgba(17,34,51,0.28)");
    expect(el.style.getPropertyValue("--ws-glow-1")).toBe("rgba(68,85,102,0.16)");
    expect(el.getAttribute("style")).not.toContain("url(");
  });
});

describe("format de l'image lu dans les octets", () => {
  const bytes = (...b: number[]) => new Uint8Array(b);
  const ascii = (s: string) => new TextEncoder().encode(s);
  it("PNG, JPEG et WebP seulement", () => {
    expect(sniffImage(bytes(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0))).toBe("image/png");
    expect(sniffImage(bytes(0xff, 0xd8, 0xff, 0xe0))).toBe("image/jpeg");
    expect(sniffImage(ascii("RIFF\u0000\u0000\u0000\u0000WEBPVP8 "))).toBe("image/webp");
    expect(sniffImage(ascii("<svg xmlns='http://www.w3.org/2000/svg'>"))).toBeNull();
    expect(sniffImage(ascii("GIF89a"))).toBeNull();
    expect(sniffImage(ascii("RIFF\u0000\u0000\u0000\u0000WAVE"))).toBeNull();
    expect(sniffImage(bytes())).toBeNull();
  });
});
