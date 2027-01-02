import { test, expect } from "@playwright/test";

// D-30: keyboard and screen-reader basics for the app shell and shared dialogs.
// These use only Playwright so they run in the existing chromium project.

test("skip link is the first tab stop and moves focus to the main content", async ({ page }) => {
  await page.goto("/libraries/");
  await page.keyboard.press("Tab");
  await expect(page.locator(":focus")).toHaveAttribute("href", "#main-content");
  await page.keyboard.press("Enter");
  await expect(page.locator("#main-content")).toBeFocused();
});

test("a dialog is named, traps focus, closes on Escape and restores focus", async ({ page }) => {
  await page.goto("/sysadmin/users/");
  const opener = page.locator('[data-action="open-create"]').first();
  await opener.focus();
  await opener.click();

  const dialog = page.locator("#create-overlay");
  await expect(dialog).toBeVisible();
  await expect(dialog).toHaveAttribute("aria-labelledby", "create-user-dialog-title");
  // The accessible name comes from the title heading, not a generic "dialog".
  await expect(page.getByRole("dialog", { name: /new user|新建用户/i })).toBeVisible();

  // Everything around the dialog is inert, including the app chrome.
  await expect(page.locator("header").first()).toHaveAttribute("inert", "");
  // Focus moves into the dialog and Tab never escapes it.
  const focusInsideDialog = () =>
    page.evaluate(() => {
      const d = document.getElementById("create-overlay");
      return !!d && d.contains(document.activeElement);
    });
  await expect.poll(focusInsideDialog).toBe(true);
  for (let i = 0; i < 12; i++) {
    await page.keyboard.press("Tab");
    expect(await focusInsideDialog()).toBe(true);
  }

  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(page.locator("header").first()).not.toHaveAttribute("inert", "");
  await expect(opener).toBeFocused();
});
