import {describe, expect, it} from 'vitest'
import {isJarEntryEditable} from './jarEntryEdit'

describe('isJarEntryEditable', () => {
  it('完整加载的文本条目允许编辑', () => {
    expect(isJarEntryEditable({content: 'server:', truncated: false})).toBe(true)
  })

  it('空文本条目也允许编辑', () => {
    expect(isJarEntryEditable({content: '', truncated: false})).toBe(true)
  })

  it('截断加载的条目禁止编辑，避免把前 1 MB 写回覆盖完整文件', () => {
    expect(isJarEntryEditable({content: '部分内容', truncated: true})).toBe(false)
  })

  it('内容尚未加载时不可编辑', () => {
    expect(isJarEntryEditable({truncated: false})).toBe(false)
  })
})
