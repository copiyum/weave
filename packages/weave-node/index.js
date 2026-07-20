'use strict'

const targets = {
  'darwin-arm64': 'darwin-arm64',
  'darwin-x64': 'darwin-x64',
  'linux-arm64': 'linux-arm64-gnu',
  'linux-x64': 'linux-x64-gnu',
  'win32-x64': 'win32-x64-msvc',
}

const platform = `${process.platform}-${process.arch}`
const target = targets[platform]

if (!target) {
  throw new Error(`Unsupported platform: ${platform}`)
}

try {
  module.exports = require(`./weave.${target}.node`)
} catch (cause) {
  const error = new Error(`Cannot load native binding for ${platform}`)
  error.cause = cause
  throw error
}
