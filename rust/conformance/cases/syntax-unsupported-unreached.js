// Unsupported syntax fails the program before any of it runs: nothing is logged, a try block doesn't catch it, and
// syntax that would never be reached counts.
console.log("before")
try { if (false) debugger } catch {}
return 1
