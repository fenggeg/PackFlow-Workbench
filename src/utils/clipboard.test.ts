import {afterEach, describe, expect, it, vi} from 'vitest'
import {copyText} from './clipboard'

const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator')

const setNavigator = (value: unknown) => {
  Object.defineProperty(globalThis, 'navigator', {
    value,
    configurable: true,
    writable: true,
  })
}

afterEach(() => {
  if (originalNavigator) {
    Object.defineProperty(globalThis, 'navigator', originalNavigator)
  } else {
    Reflect.deleteProperty(globalThis, 'navigator')
  }
})

describe('copyText', () => {
  it('写入剪贴板', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    setNavigator({clipboard: {writeText}})
    await copyText('hello')
    expect(writeText).toHaveBeenCalledWith('hello')
  })

  it('剪贴板不可用时抛错而不是静默成功', async () => {
    setNavigator({})
    await expect(copyText('hello')).rejects.toThrow('当前环境不支持剪贴板操作')
  })
})
