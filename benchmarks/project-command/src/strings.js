export function normalize(str) {
  return str.trim().toLowerCase();
}

export function hasPrefix(str, prefix) {
  return str.startsWith(prefix);
}

export function hasSuffix(str, suffix) {
  return str.endsWith(suffix);
}

export function isEmail(str) {
  return /^[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}$/.test(str);
}

export function truncate(str, maxLen) {
  if (str.length <= maxLen) {
    return str;
  }
  return str.slice(0, maxLen) + '...';
}

export function countWords(str) {
  const cleaned = str.trim();
  if (cleaned.length === 0) {
    return 0;
  }
  return cleaned.split(/\s+/).length;
}
