{
  const params = new URLSearchParams(location.search)
  const lang = params.get("lang") === "en" ? "en" : "es"
  const root = document.documentElement
  if (lang === "en") {
    root.lang = lang
    document.querySelector("#site").replaceChildren(document.querySelector("#english").content)
  }
  document.querySelector("#english").remove()
  const buttons = [...document.querySelectorAll(".picker button")]
  const picker = document.querySelector(".picker select")
  const initial = [...picker.options].find(option=>option.value===params.get("logo"))
  if(initial) picker.value=initial.value
  const updateLink = () => {
    const link = document.querySelector(".lang")
    const theme = buttons.find(button=>button.getAttribute("aria-pressed")==="true").value
    link.href = "?" + new URLSearchParams({lang:link.lang,theme,logo:picker.value})
  }
  const setSymbol = () => {
    const option = picker.selectedOptions[0]
    for(const path of document.querySelectorAll("[data-symbol]")) path.setAttribute("d",option.dataset.path)
    document.querySelector('link[rel="icon"]').href = "data:image/svg+xml," + option.dataset.icon
    updateLink()
  }
  picker.addEventListener("change",setSymbol)
  const setTheme = theme => {
    root.classList.remove(...buttons.map(button => button.value))
    root.classList.add(theme)
    for (const button of buttons) button.setAttribute("aria-pressed",button.value === theme)
    updateLink()
    for (const logo of document.querySelectorAll(".logo")) logo.href = "#main"
    window.dispatchEvent(new Event("resize"))
  }
  for(const button of buttons) button.addEventListener("click",()=>{
    setTheme(button.value)
    window.scrollTo({top:0,behavior:"instant"})
  })
  setTheme(buttons.find(button=>button.value===params.get("theme"))?.value ?? "irati")
  setSymbol()
}
