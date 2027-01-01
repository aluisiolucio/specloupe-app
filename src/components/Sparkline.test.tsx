import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { Sparkline } from "./Sparkline";

/** Outlines of the filled areas, the only paths drawn with an opacity. */
function areas(values: Array<number | null>): string[] {
  const markup = renderToStaticMarkup(<Sparkline values={values} min={0} max={10} />);
  return [...markup.matchAll(/<path d="([^"]+)"[^>]*opacity=/g)].map((match) => match[1]);
}

describe("Sparkline fill", () => {
  it("goes down to the baseline at both ends", () => {
    expect(areas([5, 10, 5])).toEqual([
      "M0.00 40 L0.00 20.00 L80.00 0.00 L160.00 20.00 L160.00 40 Z",
    ]);
  });

  it("fills each side of a gap on its own", () => {
    expect(areas([5, 10, null, 10, 5])).toEqual([
      "M0.00 40 L0.00 20.00 L40.00 0.00 L40.00 40 Z",
      "M120.00 40 L120.00 0.00 L160.00 20.00 L160.00 40 Z",
    ]);
  });
});
