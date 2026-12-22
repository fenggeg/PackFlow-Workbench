export interface TextDiffLine {
  kind: 'same' | 'add' | 'remove'
  text: string
}

export interface TextDiffResult {
  lines: TextDiffLine[]
  truncated: boolean
}

const DEFAULT_MAX_LINES = 400

/** 简单的按行 LCS diff：对超大文本截断到 maxLines，避免 O(n*m) 过大 */
export function diffTextLines(
  before: string,
  after: string,
  maxLines = DEFAULT_MAX_LINES,
): TextDiffResult {
  const beforeLines = before.split(/\r?\n/)
  const afterLines = after.split(/\r?\n/)
  const truncated = beforeLines.length > maxLines || afterLines.length > maxLines
  const a = truncated ? beforeLines.slice(0, maxLines) : beforeLines
  const b = truncated ? afterLines.slice(0, maxLines) : afterLines

  const rows = a.length + 1
  const cols = b.length + 1
  const dp: number[][] = Array.from({length: rows}, () => new Array<number>(cols).fill(0))
  for (let i = a.length - 1; i >= 0; i -= 1) {
    for (let j = b.length - 1; j >= 0; j -= 1) {
      dp[i][j] = a[i] === b[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1])
    }
  }

  const lines: TextDiffLine[] = []
  let i = 0
  let j = 0
  while (i < a.length && j < b.length) {
    if (a[i] === b[j]) {
      lines.push({kind: 'same', text: a[i]})
      i += 1
      j += 1
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      lines.push({kind: 'remove', text: a[i]})
      i += 1
    } else {
      lines.push({kind: 'add', text: b[j]})
      j += 1
    }
  }
  while (i < a.length) {
    lines.push({kind: 'remove', text: a[i]})
    i += 1
  }
  while (j < b.length) {
    lines.push({kind: 'add', text: b[j]})
    j += 1
  }
  return {lines, truncated}
}
