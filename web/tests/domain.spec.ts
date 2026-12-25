import { expect, test } from '@playwright/test'
import { counterpart } from '../src/domain'

test('www is offered for main domains, and the opposite', () => {
  for (const [domain, other] of [
    ['example.com', 'www.example.com'],
    ['www.example.com', 'example.com'],
    ['example.com.br', 'www.example.com.br'],
    ['example.co.uk', 'www.example.co.uk'],
    ['www.shop.example.com', 'shop.example.com'],
    ['shop.example.com', null],
    ['shop.example.com.br', null],
  ] as const) {
    expect(counterpart(domain), domain).toBe(other)
  }
})
