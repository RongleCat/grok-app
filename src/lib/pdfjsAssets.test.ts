import { readdirSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { getDocument } from "pdfjs-dist/legacy/build/pdf.mjs";
import { isPdfjsAsset, pdfjsAssetOptions } from "./pdfjsAssets";

const pdfjsRoot = path.resolve(__dirname, "../../node_modules/pdfjs-dist");
const shipped = ["cmaps", "wasm"].flatMap((dir) =>
  readdirSync(path.join(pdfjsRoot, dir))
    .map((name) => `${dir}/${name}`)
    .filter(isPdfjsAsset),
);

/** One page with 你好 in STSong-Light, stored as GBK codes (GBK-EUC-H). */
function chinesePdf(): Uint8Array {
  const content = "BT /F1 24 Tf 20 20 Td <C4E3BAC3> Tj ET";
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 60] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    `<< /Length ${content.length} >>\nstream\n${content}\nendstream`,
    "<< /Type /Font /Subtype /Type0 /BaseFont /STSong-Light /Encoding /GBK-EUC-H /DescendantFonts [6 0 R] >>",
    "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /STSong-Light /CIDSystemInfo << /Registry (Adobe) /Ordering (GB1) /Supplement 2 >> /DW 1000 /FontDescriptor 7 0 R >>",
    "<< /Type /FontDescriptor /FontName /STSong-Light /Flags 4 /FontBBox [-25 -254 1000 880] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 93 >>",
  ];
  const body = objects
    .map((obj, i) => `${i + 1} 0 obj\n${obj}\nendobj\n`)
    .join("");
  return new TextEncoder().encode(
    `%PDF-1.4\n${body}trailer\n<< /Size 8 /Root 1 0 R >>\n%%EOF\n`,
  );
}

async function readText(options: object): Promise<string> {
  const task = getDocument({ data: chinesePdf(), verbosity: 0, ...options });
  try {
    const page = await (await task.promise).getPage(1);
    const { items } = await page.getTextContent();
    return items.map((item) => ("str" in item ? item.str : "")).join("");
  } finally {
    await task.destroy();
  }
}

describe("isPdfjsAsset", () => {
  it("ships the character maps and the JPEG 2000 decoder", () => {
    expect(shipped).toContain("cmaps/UniGB-UCS2-H.bcmap");
    expect(shipped).toContain("cmaps/90ms-RKSJ-H.bcmap");
    expect(shipped).toContain("cmaps/KSCms-UHC-H.bcmap");
    expect(shipped).toContain("wasm/openjpeg.wasm");
    expect(shipped).toContain("wasm/openjpeg_nowasm_fallback.js");
  });

  it("does not match files outside the two folders", () => {
    expect(isPdfjsAsset("build/pdf.mjs")).toBe(false);
    expect(isPdfjsAsset("cmaps/../package.json")).toBe(false);
    expect(isPdfjsAsset("cmaps/x/../../a.bcmap")).toBe(false);
  });
});

describe("pdfjsAssetOptions", () => {
  it("builds folder URLs below the base URL", () => {
    for (const base of ["/", ""]) {
      expect(pdfjsAssetOptions(base)).toEqual({
        cMapUrl: "/assets/pdfjs/cmaps/",
        cMapPacked: true,
        wasmUrl: "/assets/pdfjs/wasm/",
      });
    }
    expect(pdfjsAssetOptions("/app/").cMapUrl).toBe("/app/assets/pdfjs/cmaps/");
  });

  it("lets pdf.js read Chinese text that needs a character map", async () => {
    const options = pdfjsAssetOptions(`${pdfjsRoot}/`);
    const cMapUrl = options.cMapUrl.replace("assets/pdfjs/", "");
    expect(await readText({ ...options, cMapUrl })).toBe("你好");
  });
});
