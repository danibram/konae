const { chromium } = require("playwright")
const origin = process.argv[2]
const [email, password] = JSON.parse(require("node:fs").readFileSync(0, "utf8"))
if (!/^http:\/\/[a-z-]+\.localhost:\d+$/.test(origin)) throw Error("Expected a local test origin")

async function run() {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH })
  try {
    const page = await browser.newPage({ serviceWorkers: "block" })
    await page.route("**/*", route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort())
    page.setDefaultTimeout(12000)
    const errors = []
    page.on("pageerror", error => errors.push(error.message))
    await page.goto(origin + "/dashboard/directory")
    await page.locator('#auth input[name="email"]').fill(email)
    await page.locator('#auth input[name="password"]').fill(password)
    await page.getByRole("button", { name: "Sign in", exact: true }).click()
    const patient = page.getByText("SyntheticClinic").filter({ visible: true }).first()
    await patient.waitFor()
    await page.reload()
    await patient.waitFor()
    if (errors.length) throw Error(errors.join(", "))
    console.log("Chromium signed in, rendered and reloaded the synthetic directory with S3 offline")
  } finally {
    await browser.close()
  }
}
run().catch(error => { console.error(error); process.exitCode = 1 })
