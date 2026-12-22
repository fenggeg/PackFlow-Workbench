import {describe, expect, it} from 'vitest'
import {EXTRA_ARG_PRESETS, PROFILE_PRESETS, togglePresetValue} from './buildPresets'

describe('buildPresets', () => {
  it('切换预设时添加或移除且不重复', () => {
    expect(togglePresetValue(['dev'], 'test')).toEqual(['dev', 'test'])
    expect(togglePresetValue(['dev', 'test'], 'dev')).toEqual(['test'])
    expect(togglePresetValue([], '-DskipDocker')).toEqual(['-DskipDocker'])
  })

  it('预设列表包含常用 profile 与 Spring Boot 跳过参数', () => {
    expect(PROFILE_PRESETS.map((preset) => preset.value)).toContain('prod')
    expect(EXTRA_ARG_PRESETS.map((preset) => preset.value)).toContain('-Dspring-boot.repackage.skip=true')
  })
})
