import {describe, expect, it} from 'vitest'
import {diffTextLines} from './textDiff'

describe('diffTextLines', () => {
  it('输出新增、移除与未变化的行', () => {
    const result = diffTextLines('a\nb\nc', 'a\nx\nc\nd')
    expect(result.truncated).toBe(false)
    expect(result.lines).toEqual([
      {kind: 'same', text: 'a'},
      {kind: 'remove', text: 'b'},
      {kind: 'add', text: 'x'},
      {kind: 'same', text: 'c'},
      {kind: 'add', text: 'd'},
    ])
  })

  it('相同文本只有 same 行', () => {
    const result = diffTextLines('same\ntext', 'same\ntext')
    expect(result.lines.every((line) => line.kind === 'same')).toBe(true)
  })

  it('超过行上限时截断并标记', () => {
    const before = Array.from({length: 10}, (_, index) => `line-${index}`).join('\n')
    const after = Array.from({length: 10}, (_, index) => `line-${index}${index === 9 ? '-changed' : ''}`).join('\n')
    const result = diffTextLines(before, after, 5)
    expect(result.truncated).toBe(true)
    expect(result.lines.every((line) => !line.text.includes('line-9'))).toBe(true)
  })
})
