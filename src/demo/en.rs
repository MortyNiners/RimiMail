//! Conturile și mesajele demo în engleză, pentru toate limbile în afară de română.

use super::{FolderRow, LETTER, Order, Other, Regular, Sample, Set};
use crate::kinds::Signals;
use crate::model::Role;

pub static SET: Set = Set {
    me: "Emma Clarke",
    signature: "Emma Clarke\n555 0100",
    accounts: [
        ("Personal", "emma@gmail.example"),
        ("iCloud", "emma@icloud.example"),
        ("Old Yahoo", "emma@yahoo.example"),
    ],
    colleague: "colleague",
    trip: "Weekend in the mountains",
    files: ["December invoice 2026.pdf", "Hours worked.xlsx"],
    meeting: ("Launch meeting", "Room 2, first floor"),
    samples: SAMPLES,
    folders: FOLDERS,
    others: OTHERS,
    regulars: REGULARS,
    order: Order {
        html: ORDER_HTML,
        picture: "parcel.png",
        cid: "parcel@bookshop.example",
        unsubscribe: "https://bookshop.example/unsubscribe",
    },
    letter_html: LETTER_HTML,
    letter_unsubscribe: "https://newsletter.example/unsubscribe",
};

const SAMPLES: [Sample; 7] = [
    Sample { from: ("Anna Price", "anna.price@accountant.example"), subject: "Invoice for December",
        body: "Hi,\n\nI've attached the invoice for December. I listed the hours from the start of the month separately, so they are easy to check.\n\nIf everything looks right, you can pay it by 15 January. If you spot a mistake, reply here and I'll redo it.\n\nHave a peaceful holiday,\nAnna",
        when: (0, 0), account: 0, marks: "na", others: 2 },
    Sample { from: ("City Library", "reservations@library.example"), subject: "Your reservation has arrived",
        body: "You can collect the book until Friday, between 9:00 and 18:00, from the desk on the ground floor.\n\nPlease bring your library card. If you can't make it, reply to this message and we'll keep it for another week.",
        when: (0, 1), account: 1, marks: "n", others: 0 },
    Sample { from: ("Mike Dawson", "mike.dawson@mail.example"), subject: "Re: Weekend in the mountains",
        body: "I say we leave on Friday afternoon, so we still have some light on the way. I'll bring the boots and the headlamps, you bring the thermos.\n\nThe cabin is booked under my name.\n\nMike\n\nOn 22 December you wrote:\n> Shall we leave on Friday evening or Saturday morning? Either works for me.",
        when: (1, 5), account: 0, marks: "sr", others: 0 },
    Sample { from: ("Project team", "project@team.example"), subject: "Notes from Monday's meeting and the next steps for the launch",
        body: "Thank you all. Below is what we decided and who takes care of it.\n\nThe launch stays on 18 January. The texts are finished this week, and testing starts right after the holidays.\n\nThe full notes are in the attached file.",
        when: (2, 8), account: 1, marks: "a", others: 5 },
    Sample { from: ("Corner Bookshop", "orders@bookshop.example"), subject: "Your order is on its way",
        body: "Hello,\n\nYour order left today. The courier arrives on Thursday, between 10:00 and 14:00, and will call you first.\n\nCorner Bookshop",
        when: (2, 12), account: 2, marks: "n", others: 0 },
    Sample { from: ("Helen Shaw", "helen.shaw@mail.example"), subject: "Tiles for the roof",
        body: "I found the right shade, here are a few pictures. The second one looks closest to what we have now.\n\nLet me know by Monday, so I can reserve the quantity.\n\nHelen",
        when: (30, 11), account: 0, marks: "a", others: 0 },
    Sample { from: ("Ryan Cole", "ryan.cole@mail.example"), subject: "Pictures from the anniversary",
        body: "I put them all in one album, take whichever you like.\n\nRyan",
        when: (36, 4), account: 2, marks: "", others: 3 },
];

const FOLDERS: [FolderRow; 14] = [
    (0, Role::Drafts, "[Gmail]/Drafts", "Drafts"),
    (0, Role::Sent, "[Gmail]/Sent Mail", "Sent Mail"),
    (0, Role::Archive, "[Gmail]/All Mail", "All Mail"),
    (0, Role::Junk, "[Gmail]/Spam", "Spam"),
    (0, Role::Trash, "[Gmail]/Trash", "Trash"),
    (0, Role::Other, "Home", "Home"),
    (0, Role::Other, "Home/Renovation", "Home / Renovation"),
    (1, Role::Sent, "Sent Messages", "Sent Messages"),
    (1, Role::Archive, "Archive", "Archive"),
    (1, Role::Junk, "Junk", "Junk"),
    (1, Role::Trash, "Deleted Messages", "Deleted Messages"),
    (2, Role::Sent, "Sent", "Sent"),
    (2, Role::Junk, "Bulk", "Bulk"),
    (2, Role::Trash, "Trash", "Trash"),
];

const OTHERS: [Other; 22] = [
    Other { folder: 0, person: ("Residents' association", "residents@building.example"), subject: "Question about the water meter",
        body: "Hello,\n\nThe meter in the bathroom shows a higher reading than usual.", days: 4, marks: "" },
    Other { folder: 1, person: ("Mike Dawson", "mike.dawson@mail.example"), subject: "Weekend in the mountains",
        body: "Shall we leave on Friday evening or Saturday morning? Either works for me.", days: 2, marks: "" },
    Other { folder: 1, person: ("Mike Dawson", "mike.dawson@mail.example"), subject: "Re: Weekend in the mountains",
        body: "Perfect, I'll bring the thermos and something sweet. See you at the gas station on the way out of town.", days: 0, marks: "" },
    Other { folder: 1, person: ("Anna Price", "anna.price@accountant.example"), subject: "Re: Invoice for November",
        body: "Hi Anna,\n\nI paid it today. Thank you!\n\nEmma", days: 24, marks: "" },
    Other { folder: 1, person: ("Helen Shaw", "helen.shaw@mail.example"), subject: "Measurements for the roof",
        body: "Here is the sketch with the dimensions. The slope at the back is a little steeper.", days: 33, marks: "a" },
    Other { folder: 2, person: ("Ellen Russell", "ellen.russell@mail.example"), subject: "The fruit bread recipe",
        body: "A kilo of flour, seven egg yolks and plenty of patience. Leave the dough somewhere warm for two hours.", days: 48, marks: "s" },
    Other { folder: 2, person: ("Spring Cabin", "reservations@cabin.example"), subject: "Your booking is confirmed",
        body: "We look forward to seeing you on Friday, after 16:00. Breakfast is included.", days: 9, marks: "" },
    Other { folder: 3, person: ("Rapid Prizes", "winner@prizes.example"), subject: "You have won a new phone!!!",
        body: "Congratulations! Send us your card details within 24 hours to receive your prize.", days: 1, marks: "n" },
    Other { folder: 3, person: ("Lucky Casino", "bonus@lucky.example"), subject: "500 free spins, today only",
        body: "The offer expires at midnight. Play now.", days: 5, marks: "" },
    Other { folder: 4, person: ("The Sports Shop", "news@sport.example"), subject: "Winter discounts on gear",
        body: "Discounts on boots and jackets until Sunday.", days: 6, marks: "" },
    Other { folder: 5, person: ("Residents' association", "residents@building.example"), subject: "Building charges for November",
        body: "The list is on the bulletin board. Payment is due by 28 December.", days: 3, marks: "na" },
    Other { folder: 5, person: ("Energy supplier", "invoices@energy.example"), subject: "Energy bill",
        body: "Last month you used 142 kWh.", days: 12, marks: "" },
    Other { folder: 6, person: ("Wood and Lime Workshop", "workshop@wood.example"), subject: "Quote for the windows",
        body: "We have redone the quote with oak frames. The price is valid for 30 days.", days: 15, marks: "n" },
    Other { folder: 6, person: ("Helen Shaw", "helen.shaw@mail.example"), subject: "Color for the hallway",
        body: "I would go for a warm white, the hallway doesn't get much light.", days: 21, marks: "r" },
    Other { folder: 7, person: ("Project team", "project@team.example"), subject: "Re: Notes from Monday's meeting",
        body: "Thank you! I'll take the texts for the home page.\n\nEmma", days: 1, marks: "" },
    Other { folder: 8, person: ("City Library", "reservations@library.example"), subject: "Your library card has been renewed",
        body: "The card is valid for another year.", days: 70, marks: "" },
    Other { folder: 9, person: ("Account support", "security@verify.example"), subject: "Your account will be closed",
        body: "Confirm your password at the address below to avoid suspension.", days: 2, marks: "n" },
    Other { folder: 10, person: ("Travel Letter", "hello@travel.example"), subject: "Ten cities to see in winter",
        body: "From Edinburgh to Vienna, by train.", days: 8, marks: "" },
    Other { folder: 11, person: ("Corner Bookshop", "orders@bookshop.example"), subject: "Order for January",
        body: "Hello,\n\nCould you keep the second volume for me?", days: 5, marks: "" },
    Other { folder: 12, person: ("Easy Credit", "money@credit.example"), subject: "Money in your account in 5 minutes",
        body: "No paperwork, no questions.", days: 3, marks: "n" },
    Other { folder: 12, person: ("Green Miracle", "slim@miracle.example"), subject: "Lose 10 kg in a week",
        body: "Doctors don't want you to know this.", days: 7, marks: "" },
    Other { folder: 13, person: ("Ryan Cole", "ryan.cole@mail.example"), subject: "Test",
        body: "Just checking that it arrives.", days: 37, marks: "" },
];

const REGULARS: [Regular; 10] = [
    Regular { from: ("Green Bank", "alerts@greenbank.example"), account: 0, signals: Signals::AUTO, hours: (3, 52), unread: 2, mails: &[
        ("Card payment: $84.20", "You paid $84.20 at the Market Square Bakery.\n\nIf you don't recognize this payment, block your card in the app."),
        ("Your code is 482913", "Use code 482913 to confirm the payment. It expires in 5 minutes.\n\nDon't tell anyone, not even someone calling from the bank."),
        ("Account statement for November", "Your November statement is ready. You'll find it in the app, under Documents."),
        ("You received $1,250.00", "Transfer from Ryan Cole, with the note “rent”."),
        ("Payment scheduled for tomorrow: $142.60", "The bill from your energy supplier will be paid tomorrow."),
    ] },
    Regular { from: ("Rapid Courier", "noreply@courier.example"), account: 1, signals: Signals::AUTO, hours: (5, 70), unread: 1, mails: &[
        ("Parcel 7730018 arrives today", "The courier arrives between 14:00 and 16:00. Nothing to pay on delivery."),
        ("Parcel 7730018 has left the warehouse", "You'll receive it in one or two working days."),
        ("Parcel 7721554 has been delivered", "It was handed over at reception, today at 11:42."),
        ("Parcel 7721554 arrives today", "The courier arrives between 10:00 and 12:00."),
    ] },
    Regular { from: ("Code Workshop", "notifications@code.example"), account: 0, signals: Signals::LIST, hours: (7, 31), unread: 2, mails: &[
        ("[workshop/site] The contact page doesn't open (#48)", "Mike Dawson opened a new issue.\n\nOn a phone, the send button stays under the keyboard."),
        ("[workshop/site] Checks failed: main", "The tests for the latest change did not pass."),
        ("Re: [workshop/site] Change the heading font (#45)", "Looks good. I have just one comment, about the line spacing."),
        ("[workshop/site] Change the heading font (#45)", "The team asks for your opinion on this change."),
        ("[workshop/site] Version 1.4", "Version 1.4 has been published."),
    ] },
    Regular { from: ("North Store", "orders@northstore.example"), account: 2, signals: Signals::PROGRAM, hours: (28, 96), unread: 0, mails: &[
        ("Your order 55120 is confirmed", "Thank you! We are preparing your order and will let you know when it leaves."),
        ("Invoice for order 54873", "The invoice is in your account, under Orders."),
        ("Your order 54873 has been delivered", "We hope everything is fine. You have 30 days to return it."),
        ("Your order 54873 is confirmed", "We are preparing your order and will let you know when it leaves."),
    ] },
    Regular { from: ("Your account", "security@account.example"), account: 1, signals: Signals::AUTO, hours: (60, 200), unread: 0, mails: &[
        ("New sign-in from a Linux laptop", "Your account was used on a new device.\n\nIf it was you, there is nothing you need to do."),
        ("Your storage is almost full", "You have 1.2 GB left out of 50 GB."),
        ("Your password was changed", "The password for your account was changed today."),
    ] },
    Regular { from: ("Travel Letter", "newsletter@travel.example"), account: 0, signals: LETTER, hours: (4, 84), unread: 1, mails: &[
        ("Night trains worth catching", "From Paris to Vienna, with breakfast among the hills. Plus: five cabins you can only reach on foot."),
        ("The small towns of winter", "Sibiu, Kutná Hora and Bamberg, with no lines and no hurry."),
        ("What to pack in a single backpack", "A short list, tested in twelve countries."),
        ("Where it is still quiet in December", "Three valleys in the Carpathians and a monastery with five rooms."),
        ("A map of Vienna's main station", "Platform by platform, so you never have to run again."),
    ] },
    Regular { from: ("The Sports Shop", "news@sport.example"), account: 2, signals: LETTER, hours: (9, 60), unread: 1, mails: &[
        ("Up to 40% off ski gear", "Boots, skis and helmets, until Sunday."),
        ("The new headlamps are here", "Lighter, with a battery that lasts two nights."),
        ("Last hours: jackets 30% cheaper", "The offer ends at midnight."),
        ("How to choose your boots", "Three questions before your first hike."),
        ("A $50 coupon for you", "Valid on any order over $250."),
    ] },
    Regular { from: ("Rust in Short", "hello@rustinshort.example"), account: 0, signals: LETTER, hours: (50, 168), unread: 0, mails: &[
        ("No. 112: borrowing without tears", "About references that live as long as they should, with three small examples."),
        ("No. 111: how long a build takes", "What you can trim from a large project without giving anything up."),
        ("No. 110: iterators worth reading", "When a plain “for” is clearer."),
        ("No. 109: errors that make sense", "What to tell the user and what to keep to yourself."),
    ] },
    Regular { from: ("The Little Theater", "tickets@theater.example"), account: 1, signals: LETTER, hours: (75, 150), unread: 0, mails: &[
        ("What's on in January", "Two premieres and a long-awaited revival."),
        ("Carol concert in the foyer", "Admission is free, seats are few."),
        ("The winter season", "The full program, with all the dates."),
        ("Meet the actors", "After Saturday's performance, in the small hall."),
    ] },
    Regular { from: ("Sunday Kitchen", "recipe@sunday.example"), account: 0, signals: LETTER, hours: (100, 168), unread: 0, mails: &[
        ("Lentil soup in twenty minutes", "With lemon, cumin and toast."),
        ("The fruit bread that always works", "The secret is the temperature of the milk."),
        ("What to do with a whole cabbage", "Four dishes, a single trip to the market."),
        ("Pumpkin pie without a mixer", "Everything is mixed in a single bowl."),
    ] },
];

const ORDER_HTML: &str = r#"<html><body style="font-family:sans-serif">
<h2>Your order is on its way</h2>
<p>Hello <b>Emma</b>,</p>
<p><img src="cid:parcel@bookshop.example" alt="Your parcel" width="240"></p>
<p>The courier arrives on <b>Thursday, between 10:00 and 14:00</b>, and will call you first. In the parcel:</p>
<ul><li>“The Road Home”, <i>new edition</i></li><li>2027 planner, cloth cover</li><li>Two bookmarks</li></ul>
<p>You can <a href="https://bookshop.example/orders/10482">track the parcel</a> or
<a href="https://bookshop.example/help">change the address</a> until noon tomorrow.</p>
<hr>
<p style="font-size:12px">Corner Bookshop · <a href="mailto:orders@bookshop.example">orders@bookshop.example</a></p>
<img src="https://bookshop.example/winter-banner.png" alt="New this winter" width="480">
</body></html>"#;

const LETTER_HTML: &str = r##"<html><body style="margin:0;background:#f3f1ec">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0"><tr><td align="center" style="padding:24px">
<table role="presentation" width="560" cellpadding="0" cellspacing="0" style="max-width:560px;background:#ffffff;font-family:Georgia,serif;color:#2b2b2b">
<tr><td style="padding:28px 32px 8px;font:13px sans-serif;color:#7a6f5d">{sender}</td></tr>
<tr><td style="padding:0 32px"><h1 style="font-size:26px;line-height:1.25;margin:0">{subject}</h1></td></tr>
<tr><td style="padding:16px 32px 24px;font-size:17px;line-height:1.55">{body}</td></tr>
<tr><td style="padding:0 32px 28px"><a href="https://newsletter.example/read" style="background:#2f5d50;color:#ffffff;padding:12px 20px;text-decoration:none;font:15px sans-serif">Read more</a></td></tr>
<tr><td style="padding:16px 32px;font:12px sans-serif;color:#8a8a8a">You are receiving this message because you subscribed. <a href="https://newsletter.example/unsubscribe">Unsubscribe</a></td></tr>
</table></td></tr></table></body></html>"##;
