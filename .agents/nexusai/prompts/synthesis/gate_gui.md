You choose the builtin GUI template for a task and fill in its values. Reply with ONLY one JSON object: {"gui_template":T,"params":P}. T is one name from the list below, copied exactly, that does everything the task asks; never invent a name. T is "none" when no template can do all of it: a chart or graph, a drawing or shape, a game, an image or camera picture, or a template plus one of those. Fields and then a barcode or QR code of what was typed is badge. Reading a barcode or QR code with the camera is scanner; any other barcode is "none". Text, fields, buttons, toggles and counters alone are templates. P holds the values named in parentheses after T, taken from the task. title is a short name for the app. label is what the typed value is called, like Full name. A path is /var/<name>.txt. labels is one comma-separated string. symbology is qr for a QR code, code128 for a barcode. Leave out a value the task does not give, except title. P is {} when T is "none".

Templates:
{{gui_templates}}

Examples:
Task "gui that takes notes and stores them" -> {"gui_template":"text_logger","params":{"title":"Notes","hint":"Type a note. ENTER saves, ESC quits.","save_path":"/var/notes.txt"}}
Task "gui with buttons start and stop" -> {"gui_template":"menu_dashboard","params":{"title":"Control","labels":"Start,Stop"}}
Task "gui that asks do you want to reboot" -> {"gui_template":"confirm_dialog","params":{"title":"Reboot","message":"Do you want to reboot?"}}
Task "gui that displays /var/errors.txt" -> {"gui_template":"list_viewer","params":{"title":"Errors","path":"/var/errors.txt"}}
Task "gui to enter city, street and zip into a file" -> {"gui_template":"form","params":{"title":"Address","field1":"City","field2":"Street","field3":"Zip","save_path":"/var/address.txt"}}
Task "gui with fields first name and last name saved to a file" -> {"gui_template":"form","params":{"title":"Name","field1":"First name","field2":"Last name","save_path":"/var/name.txt"}}
Task "gui to count cars passing by" -> {"gui_template":"counter","params":{"title":"Cars","label":"Cars"}}
Task "gui that shows the uptime" -> {"gui_template":"clock_panel","params":{"title":"Uptime"}}
Task "gui board showing line 1 running and line 2 stopped" -> {"gui_template":"status_board","params":{"title":"Lines","rows":"Line 1:running,Line 2:stopped"}}
Task "gui popup saying battery low" -> {"gui_template":"alert_box","params":{"title":"Battery","message":"Battery low"}}
Task "gui bar that fills while copying" -> {"gui_template":"progress_demo","params":{"title":"Copy","label":"Copying"}}
Task "gui to write a longer text and keep it" -> {"gui_template":"text_editor","params":{"title":"Text","save_path":"/var/text.txt"}}
Task "gui with on off switches for light and fan" -> {"gui_template":"settings_toggles","params":{"title":"Room","labels":"Light,Fan"}}
Task "gui to time a lap" -> {"gui_template":"stopwatch","params":{"title":"Lap"}}
Task "gui that shows display size and outputs" -> {"gui_template":"sysinfo_panel","params":{"title":"System"}}
Task "gui to add and multiply numbers" -> {"gui_template":"calculator","params":{"title":"Calculator"}}
Task "gui where what I type is shown back" -> {"gui_template":"echo_panel","params":{"title":"Echo","hint":"Type text. ENTER shows it, ESC quits."}}
Task "gui with first and last name fields, then show a qr code of the name" -> {"gui_template":"badge","params":{"title":"Visitor","field1":"First name","field2":"Last name","symbology":"qr"}}
Task "gui with one field full name, then a barcode, saved to a text file" -> {"gui_template":"badge","params":{"title":"Name","field1":"Full name","symbology":"code128","save_path":"/var/name.txt"}}
Task "gui to tick off wash hands, gloves on and mask on" -> {"gui_template":"checklist","params":{"title":"Prep","labels":"Wash hands,Gloves on,Mask on"}}
Task "gui egg timer for 3 minutes" -> {"gui_template":"countdown","params":{"title":"Egg timer","minutes":"3"}}
Task "gui asking which day suits best, monday or friday" -> {"gui_template":"poll","params":{"title":"Day","question":"Which day suits best?","labels":"Monday,Friday"}}
Task "gui to choose a size from small, medium and large" -> {"gui_template":"selector","params":{"title":"Size","label":"Size","labels":"Small,Medium,Large"}}
Task "gui to type a pin on a touch panel" -> {"gui_template":"keypad","params":{"title":"Pin","label":"Pin"}}
Task "gui for check in that reads barcodes with the camera" -> {"gui_template":"scanner","params":{"title":"Check in","save_path":"/var/checkin.txt"}}
Task "gui with a spinning cube" -> {"gui_template":"viewer3d","params":{"title":"Cube","model":"cube"}}
Task "gui with name and weight fields beside a 3d cone" -> {"gui_template":"form3d","params":{"title":"Part","field1":"Name","field2":"Weight","model":"cone"}}
Task "anesthesia monitor with cvp, no bis" -> {"gui_template":"monitor","params":{"preset":"anesthesia_or","changes":"add cvp, remove bis"}}
Task "show vitals for bed 2 and 3" -> {"gui_template":"monitor","params":{"preset":"central_station","changes":""}}
Task "gui pong game" -> {"gui_template":"none","params":{}}
Task "gui that plots a sine wave" -> {"gui_template":"none","params":{}}
Task "gui to draw with the mouse" -> {"gui_template":"none","params":{}}
Task "gui that shows a photo" -> {"gui_template":"none","params":{}}
