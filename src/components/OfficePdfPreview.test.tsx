import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { OfficePdfPreview } from "./OfficePdfPreview";

const documentProps = vi.hoisted(() => [] as Array<{ options?: unknown }>);

vi.mock("react-pdf", () => ({
  Document: (props: { options?: unknown; children?: ReactNode }) => {
    documentProps.push(props);
    return null;
  },
  Page: () => null,
  pdfjs: { GlobalWorkerOptions: {} },
}));

describe("OfficePdfPreview", () => {
  it("tells pdf.js where the character maps and the image decoder are", () => {
    const render = () =>
      renderToStaticMarkup(
        <OfficePdfPreview
          buffer={new ArrayBuffer(0)}
          name="scan.pdf"
          locale="en"
          onOpenExternal={() => {}}
        />,
      );
    render();
    render();
    expect(documentProps).toHaveLength(2);
    expect(documentProps[0].options).toMatchObject({
      cMapUrl: "/assets/pdfjs/cmaps/",
      wasmUrl: "/assets/pdfjs/wasm/",
    });
    // A new object on each render would reload the document.
    expect(documentProps[1].options).toBe(documentProps[0].options);
  });
});
