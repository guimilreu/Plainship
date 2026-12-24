// Runs before the first paint, so that the page never flashes.
document.documentElement.style.colorScheme = localStorage.getItem('plainship-theme') ?? ''
