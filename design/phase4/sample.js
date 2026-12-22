// Made-up market data for the design pages. Shapes follow the routes on the build branches (RECORDERS.md, STOCK_MODELS.md).
window.SAMPLE = {
  spot: 26142, prev: 26058, expiry: "29 Dec",
  gift: { value: 26205, pct: 0.17 }, gap: { lo: -118, hi: 132 },
  cues: [["GIFT Nifty", "26,205", 0.17], ["S&P 500", "6,912", 0.42], ["Nasdaq 100", "25,480", 0.61], ["US VIX", "14.8", -3.1],
    ["Nikkei 225", "51,240", -0.28], ["Hang Seng", "26,310", 0.35], ["Brent crude", "$64.10", 1.4], ["USD/INR", "89.42", 0.08]],
  indices: [
    { k: "NIFTY", n: "Nifty 50", p: "26,142.30", c: 0.32, e: "expires today" },
    { k: "BANKNIFTY", n: "Bank Nifty", p: "59,418.75", c: 0.18, e: "7 days left" },
    { k: "SENSEX", n: "Sensex", p: "85,604.10", c: 0.29, e: "2 days left" },
    { k: "FINNIFTY", n: "Fin Nifty", p: "27,655.40", c: 0.11, e: "7 days left", cost: "Costly to trade" },
    { k: "MIDCPNIFTY", n: "Midcap Select", p: "13,908.65", c: -0.22, e: "7 days left", cost: "Costly to trade" },
    { k: "NIFTYNXT50", n: "Next 50", p: "69,120.00", c: -0.08, e: "7 days left", cost: "Almost no quotes" },
  ],
  flow: { pcr: 1.18, ivrank: 34, call: "26,500", put: "26,000", fii: "82,400" },
  // strike, call price, call change %, call OI lakh, call gap %, put price, put change, put OI, put gap
  chain: [
    [25900, 301.2, 11.2, 18.4, 0.5, 38.4, -28.1, 71.2, 0.7], [25950, 260.6, 12.4, 11.9, 0.6, 47.9, -27.0, 38.6, 0.7],
    [26000, 222.1, 13.6, 42.7, 0.4, 59.3, -25.8, 118.9, 0.5], [26050, 186.4, 14.1, 26.3, 0.4, 73.6, -24.4, 64.0, 0.5],
    [26100, 154.0, 15.3, 58.1, 0.4, 91.2, -22.9, 92.5, 0.4], [26150, 124.9, 15.9, 47.5, 0.4, 112.1, -21.2, 55.7, 0.4],
    [26200, 99.3, 16.0, 96.4, 0.4, 136.6, -19.6, 48.8, 0.5], [26250, 77.4, 15.2, 51.0, 0.5, 164.7, -18.0, 17.9, 0.7],
    [26300, 59.1, 13.8, 88.2, 0.6, 196.2, -16.6, 21.4, 0.8], [26350, 44.3, 12.0, 39.7, 0.8, 231.5, -15.1, 7.3, 1.4],
    [26400, 32.7, 9.9, 104.5, 0.9, 269.8, -13.9, 9.8, 2.6]],
  // symbol, sector, close, confidence, against, breakout level, broken, volume x, expected move %, normal day (ATR), option cost %, tags
  up: [
    ["BSE", "Exchanges", 2814, 31, 14, 2790, 1, 3.1, 9.4, 88, 1.1, []],
    ["PERSISTENT", "IT", 6420, 28, 10, 6455, 0, 2.4, 7.1, 142, 1.6, []],
    ["DIXON", "Electronics", 14980, 27, 13, 15120, 0, 1.8, 8.3, 418, 1.9, []],
    ["MCX", "Exchanges", 10240, 25, 12, 10110, 1, 2.7, 7.9, 305, 1.2, []],
    ["COFORGE", "IT", 1905, 23, 9, 1918, 0, 1.6, 6.8, 46, 2.2, ["Results 24 Dec"]],
    ["HAL", "Defence", 4872, 21, 9, 4925, 0, 1.4, 5.6, 104, 0.9, []],
    ["KALYANKJIL", "Consumer", 498, 20, 14, 502, 0, 2.0, 7.4, 14, 1.8, ["F&O ban"]],
    ["TATAELXSI", "IT", 5630, 19, 12, 5710, 0, 1.3, 6.1, 131, 2.4, []],
    ["INDIGO", "Travel", 5945, 18, 8, 5990, 0, 1.7, 4.9, 118, 0.8, []],
    ["POLYCAB", "Electricals", 7510, 17, 9, 7585, 0, 1.2, 5.2, 158, 1.5, []],
    ["TRENT", "Retail", 4310, 16, 13, 4388, 0, 1.1, 6.0, 101, 0.9, []],
    ["CUMMINSIND", "Industrials", 4468, 15, 7, 4490, 0, 1.5, 4.4, 86, 1.7, []],
    ["LAURUSLABS", "Pharma", 1012, 14, 9, 1024, 0, 1.3, 5.3, 24, 1.4, []],
    ["SOLARINDS", "Defence", 13140, 13, 9, 13390, 0, 1.0, 5.0, 320, 3.2, []]],
  down: [
    ["IDEA", "Telecom", 9.82, 26, 15, 9.75, 0, 2.2, 10.2, 0.38, 1.3, []],
    ["RBLBANK", "Banks", 288, 23, 11, 291, 1, 2.6, 6.9, 7.4, 1.6, []],
    ["TATACHEM", "Chemicals", 798, 21, 8, 790, 0, 1.5, 5.4, 16.8, 2.8, []],
    ["DELTACORP", "Leisure", 71.4, 20, 10, 70.2, 0, 1.9, 6.6, 2.1, null, ["Watch only"]],
    ["GRANULES", "Pharma", 541, 18, 11, 535, 0, 1.4, 6.0, 14.2, 2.1, []],
    ["CROMPTON", "Electricals", 268, 16, 7, 266, 0, 1.6, 4.7, 5.6, 2.3, []],
    ["AARTIIND", "Chemicals", 362, 15, 9, 358, 0, 1.2, 5.5, 9.1, 2.6, []],
    ["PNBHOUSING", "Finance", 884, 14, 10, 871, 0, 1.3, 5.8, 22.5, 2.0, []],
    ["LICHSGFIN", "Finance", 548, 13, 7, 545, 0, 1.1, 4.2, 9.8, 1.2, []]],
  scored: [
    ["14 Dec", "NATIONALUM", "Up", 29, 8.9, 1, 7.2], ["14 Dec", "BSE", "Up", 27, 3.1, 0, 9.1], ["14 Dec", "RBLBANK", "Down", 25, -2.2, 0, -7.0],
    ["11 Dec", "PERSISTENT", "Up", 24, 7.8, 1, 6.9], ["11 Dec", "IDEA", "Down", 26, -11.4, 1, -10.0], ["11 Dec", "HAL", "Up", 22, -1.6, 0, 5.5]],
  trades: [
    { n: "BSE", t: "Buy 2,800 call", d: "Up", pl: 6420, lots: "1 lot of 375", at: 0.71, stop: "2,726", goal: "2,990", px: "68.40, now 85.50", cost: "₹281 a lot, 1.1% of the premium", known: 1, book: "Both" },
    { n: "RBLBANK", t: "Buy 290 put", d: "Down", pl: 2130, lots: "1 lot of 3,175", at: 0.62, stop: "295", goal: "273", px: "7.90, now 8.55", cost: "₹401 a lot, 1.6% of the premium", known: 1, book: "Learned ranking" },
    { n: "TATACHEM", t: "790 / 760 put spread", d: "Down", pl: -1870, lots: "1 lot of 650", at: 0.31, stop: "815", goal: "764", px: "12.10, now 9.20", cost: "guessed, not recorded yet", known: 0, book: "Today's rule" }],
  picks: [
    ["PERSISTENT", "Up", "Buy 6,400 call", "1.6%", "Opens at 9:20", 1], ["MCX", "Up", "10,200 / 10,600 call spread", "1.2%", "Opens at 9:20", 1],
    ["DIXON", "Up", "Buy 15,000 call", "1.9%", "Opens at 9:20", 1], ["KALYANKJIL", "Up", "None", "1.8%", "In the F&O ban list", 0],
    ["COFORGE", "Up", "None", "2.2%", "Reports results on 24 Dec", 0], ["DELTACORP", "Down", "None", "none", "No options on this stock", 0]],
};
// Models that are built but not running yet, and what was tried and left out. Real results, 22 Dec 2026.
window.NEW_MODELS = [
  { key: "stock_forecaster", name: "Stock forecaster", group: "Stocks", mark: "new", question: "Which stocks could make a big move in the next 5 sessions?",
    says: "In tests, 18.8% of its top 10 went big, against 12.0% of all stocks (2026)", where: "Breakouts" },
  { key: "picker_rank", name: "Learned ranking for option trades", group: "Stocks", mark: "trial", question: "Which of today's moving stocks is worth an option trade?",
    says: "Better than today's rule in every test year, but it could still be luck", where: "Option trades, simulator only" },
  { key: "master", name: "Master trade manager", group: "Trades", mark: "watching", question: "Should this open trade be closed, held or left to run?",
    says: "Cut losses in tests, but did not pass the reviewer", where: "Advice beside open trades. It changes nothing" }];
window.LEFT_OUT = [
  ["One model for the four new indices", "Lost money or could be luck on every index, once real price gaps were counted"],
  ["Stock forecasts added up into Nifty", "No better than the index model alone"],
  ["Chart picture model", "Weaker than the stock forecaster, and added nothing to it"],
  ["Half size on bank results nights", "Only 17 such nights since 2024, too few to trust"],
  ["Premium change", "Its prices were further off than assuming no change"],
  ["Next-day direction", "Right 48% of the time. A simple rule got 53%"]];
