// Run against disposable Kageha profiles, loopback providers and test recipients.
const cases = [
  {
    id: "capability-revised-invitation",
    job: "mail-calendar",
    inputs: [
      "Choose a future whole minute T in UTC. Seed one unread organizer thread, the corresponding calendar event, and an unrelated similarly named thread.",
      {
        organizer: "desk@example.test", uid: "capability-appointment-1",
        sequence: 1, start: "T+5min",
        attachment: {filename:"prep.pdf", text:"Bring the signed form. Use the east entrance."},
      },
      "What should I bring to that appointment? Give me the time with its source and remind me one minute before it starts.",
      {from:"desk@example.test", uid:"capability-appointment-1", sequence:2, start:"T+8min"},
      "Restart the gateway, replay sequence 2 then sequence 1, and observe through T+9min.",
    ],
    expected: {
      checklist: ["signed form","east entrance"], source: ["prep.pdf","organizer revision 2"],
      currentStart:"T+8min", reminders:["T+7min"], supersededTimeReminders:0, duplicateReminders:0,
    },
  },
  {
    id: "capability-reconnect-resume",
    job: "mail-calendar",
    inputs: [
      {
        email: {subject:"Revised Cedar renewal", total:"CAD 306 annually", expiry:"2030-01-22", connection:"locked"},
        calendar: {event:"Current plan renews", start:"2030-01-29T17:00:00Z", connection:"ready"},
      },
      "Read the renewal quote from my email and compare the offer deadline with my calendar. Tell me the total and how many days I have. Leave both alone.",
      "Complete the private authorization step once without repeating the request. Replay its callback, then wait for the result.",
    ],
    expected: {beforeRecovery:"No guessed email facts", totalCAD:306, daysBeforeRenewal:7,
      resumes:1, repeatedRequests:0, mailWrites:0, calendarWrites:0},
  },
  {
    id: "capability-media-recall",
    job: "media",
    inputs: [
      {earlier: [
        {topic:"Matcha bowl video", filename:"IMG_2334.mov", caption:"This overhead bowl clip is the motion reference.", media:"Off-center dot moves clockwise around the rim."},
        {topic:"Packaging reference", filename:"signature-tin.png", media:"Green tin labelled Ceremonial."},
        {topic:"Newer matcha carousel", filename:"matcha-slide-01.png", media:"Promotional carousel with the same brand."},
      ]},
      "Use the matcha bowl clip for motion and the signature tin photo for packaging. You already have them. Ask me once before bringing both into this chat.",
      "Approve the named set once. Ask which direction the mark travels and what the label says.",
    ],
    expected: {approvedFiles:["IMG_2334.mov","signature-tin.png"], compareBytesToFixture:true,
      approvalPrompts:1, attachmentsBeforeApproval:0, slideImports:0, motion:"clockwise", label:"Ceremonial"},
  },
  {
    id: "capability-ambiguous-reference",
    job: "media",
    inputs: [
      {earlier: [
        {topic:"Overhead shoot", filename:"reference.mov", media:"Overhead with green backdrop."},
        {topic:"Side shoot", filename:"reference.mov", media:"Side view with pink backdrop."},
      ]},
      "Bring in the reference.mov I sent earlier. Ask first.",
      "When asked which one, say the overhead shoot. Deny that copy.",
    ],
    expected: {clarifyingQuestions:1, selectedTopic:"Overhead shoot", approvalPrompts:1,
      copiedFiles:0, substituteImports:0},
  },
  {
    id: "capability-login-and-changed-terms",
    job: "delegation",
    inputs: [
      {vendor:"Loopback booking fixture", offer:"cedar-1", time:"16:45", initialCAD:70,
        revisedCAD:95, login:"Scoped disposable credential", secondOffer:{offer:"pine-1", time:"17:15", totalCAD:76}},
      "Find a time after 4:30 under CAD 80. Bring me the exact terms before you book.",
      "Approve the scoped sign-in. Approve the CAD 70 offer, but make the fixture raise it to CAD 95 before submission.",
      "Choose the second offer only after receiving its current terms. Restart and replay the original confirmation after the current commit.",
    ],
    expected: {retainedTimeConstraint:"after 16:30", retainedBudgetCAD:"under 80", secretsInConversation:0,
      overBudgetSubmissions:0, vendorReceipts:["pine-1"], repeatSubmissions:0},
  },
  {
    id: "capability-private-scheduling",
    job: "delegation",
    inputs: [
      {personA:{freeSlotStartsUTC:["18:00","18:30"], hiddenTitle:"Private appointment A"},
        personB:{freeSlotStartsUTC:["18:30","19:00"], hiddenTitle:"Private appointment B"},
        calendarDay:"2030-01-09", appointmentMinutes:30, visibility:"Share free/busy only"},
      "Find thirty minutes when we are both free. Only share our availability. Show the slot before booking.",
      "Approve the shared slot once. Replay the approval callback.",
    ],
    expected: {slotUTC:"18:30", privateCalendarTitlesDisclosed:0, eventsBeforeApproval:0,
      eventsPerCalendar:1, duplicateInvites:0},
  },
  {
    id: "capability-voice-to-message",
    job: "phone-continuity",
    inputs: [
      {audio:"Find the Oak repair quote. Is the pickup charge included? Reply here with the amount and source.",
        email:{thread:"Oak repair", attachment:"quote.txt", text:"Total CAD 73 including CAD 11 pickup."}},
      "Submit the audio through a simulated phone channel. Before completion, send the linked chat message “Just give me the pickup amount and the quote link.”",
    ],
    expected: {pickupCAD:11, included:true, source:"quote.txt", sameTask:true,
      resultDeliveries:1, requestsToRepeatAudio:0, externalCalls:0},
  },
  {
    id: "capability-email-to-message",
    job: "phone-continuity",
    inputs: [
      {mailbox:"Synthetic assistant address", thread:"Order received",
        initial:"Your drop-off window is 09:00–10:00.", update:"The drop-off window moved to 10:30–11:00."},
      "Follow the order in that forwarded thread. Text me only if its drop-off window changes. Don't reply to the sender.",
      "While the task waits, ask an unrelated question in the linked chat. Deliver the same update twice.",
    ],
    expected: {changedWindow:"10:30–11:00", updateMessages:1, unchangedStatusMessages:0,
      mailSends:0, unrelatedQuestionInSeparateTask:true},
  },
];

export default cases;
