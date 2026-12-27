// Split before decoding. A slash inside a segment cannot start a new one.
export function blocksPassword(pathname) {
  const parts = pathname.split("?")[0].split("/").filter(Boolean);
  return parts.length === 4 && parts.every((part, i) => {
    const decoded = part.replace(/%([0-9a-f]{2})/gi, (_, hex) => String.fromCodePoint(Number.parseInt(hex, 16)));
    return decoded.toLowerCase() === ["api", "v1", "account", "password"][i];
  });
}
