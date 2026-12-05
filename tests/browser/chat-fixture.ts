import { expect, type Page } from '@playwright/test'

/** Add this computer as a machine with the fixture coding tools, from Machines. */
export async function addClaudeTarget(page: Page, name: string) {
  await page.goto('/')
  await page.getByRole('button', { name: 'Add a machine' }).first().click()
  const dialog = page.getByRole('dialog', { name: 'Add a machine' })
  await dialog.getByRole('tab', { name: 'Add local machine' }).click()
  await dialog.getByRole('button', { name: 'Continue' }).click()
  await dialog.getByLabel('Name').fill(name)
  await dialog.getByRole('button', { name: 'Add machine' }).click()
  await expect(page.getByRole('region', { name: 'Software' })).toContainText('Ready')
}

/** Create a session from chat's New session dialog. */
export async function newSession(page: Page, name: string, directory: string, instructions = '') {
  await page.getByRole('button', { name: 'New session' }).last().click()
  const dialog = page.getByRole('dialog', { name: 'New session' })
  await dialog.getByLabel('Name').fill(name)
  await dialog.getByRole('combobox', { name: 'Project directory' }).fill(directory)
  if (instructions) await dialog.getByLabel('Instructions').fill(instructions)
  await dialog.getByRole('button', { name: 'Create session' }).click()
  await page
    .getByRole('dialog', { name: 'Create the directory?' })
    .getByRole('button', { name: 'Create directory' })
    .click()
  await expect(dialog).toBeHidden()
  await expect(page.getByRole('heading', { name, level: 1 })).toBeVisible()
}
