#import <UserNotifications/UserNotifications.h>
#include <stdbool.h>

extern void outpost_notifications_denied(void);
static NSString *const activityID = @"outpost.activity";

void outpost_request_notifications(void) {
    [UNUserNotificationCenter.currentNotificationCenter
        requestAuthorizationWithOptions:UNAuthorizationOptionAlert | UNAuthorizationOptionSound
        completionHandler:^(BOOL granted, NSError *error) {
            if (!granted) outpost_notifications_denied();
        }];
}

void outpost_show_notification(bool finished, bool sound) {
    UNMutableNotificationContent *content = [UNMutableNotificationContent new];
    content.title = @"Outpost";
    content.body = finished ? @"An agent finished a turn" : @"An agent needs you";
    if (sound) content.sound = UNNotificationSound.defaultSound;
    UNNotificationRequest *request = [UNNotificationRequest
        requestWithIdentifier:activityID content:content trigger:nil];
    [UNUserNotificationCenter.currentNotificationCenter addNotificationRequest:request
        withCompletionHandler:^(NSError *error) {
            if (error.code == UNErrorCodeNotificationsNotAllowed) outpost_notifications_denied();
        }];
}

void outpost_clear_notifications(void) {
    [UNUserNotificationCenter.currentNotificationCenter
        removeDeliveredNotificationsWithIdentifiers:@[activityID]];
}
